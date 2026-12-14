// SPDX-License-Identifier: GPL-3.0-or-later
//! The diskman window: a home screen with four tasks, each a short guided
//! flow, then a progress screen and a result screen.

mod theme;
mod widgets;

use crate::analyze::{ImageSummary, analyze};
use crate::compress::Compression;
use crate::disk::{DiskInfo, list_disks};
use crate::ext4::Reporter;
use crate::imager::{self, HashKind, ReadOptions, WriteOptions};
use crate::pishrink::{self, ShrinkOptions};
use crate::report::{Job, JobReporter};
use eframe::egui::{self, Color32, RichText, Sense, Ui, vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use theme::*;
use widgets::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Home,
    Shrink,
    Write,
    Backup,
    Verify,
    Running,
    Done,
}

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

#[derive(Clone)]
enum UpdState {
    Idle,
    Checking,
    UpToDate,
    Available(crate::update::Release),
    Installed(String),
    Failed(String),
}

#[derive(Default, Clone)]
struct Success {
    title: String,
    message: String,
    path: Option<PathBuf>,
    sizes: Option<(u64, u64)>,
    hashes: Vec<(String, String)>,
}

struct Outcome {
    ok: bool,
    from: Screen,
    data: Success,
    error: String,
}

struct Picked {
    path: PathBuf,
    info: Slot<ImageSummary>,
}

impl Picked {
    fn new(path: PathBuf, ctx: &egui::Context) -> Self {
        let info: Slot<ImageSummary> = Arc::new(Mutex::new(None));
        let (p2, i2, c2) = (path.clone(), info.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = analyze(&p2).map_err(|e| format!("{e:#}"));
            *i2.lock().unwrap() = Some(r);
            c2.request_repaint();
        });
        Picked { path, info }
    }
    fn summary(&self) -> Option<Result<ImageSummary, String>> {
        self.info.lock().unwrap().clone()
    }
    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

pub struct App {
    screen: Screen,
    // shrink
    sh_image: Option<Picked>,
    sh_expand: bool,
    sh_comp: Compression,
    sh_repair: bool,
    sh_parallel: bool,
    sh_adv: bool,
    // write
    wr_image: Option<Picked>,
    wr_disk: Option<String>,
    wr_verify: bool,
    wr_eject: bool,
    // backup
    bk_disk: Option<String>,
    bk_used_only: bool,
    bk_shrink: bool,
    bk_comp: Compression,
    bk_verify: bool,
    // verify
    vf_image: Option<Picked>,
    vf_disk: Option<String>,
    vf_md5: bool,
    vf_sha1: bool,
    vf_sha256: bool,
    // disks
    disks: Vec<DiskInfo>,
    show_internal: bool,
    last_scan: f64,
    // jobs
    job: Option<Arc<Job>>,
    job_title: String,
    job_icon: Icon,
    job_from: Screen,
    job_plan: Vec<&'static str>,
    success: Arc<Mutex<Option<Success>>>,
    log: Vec<String>,
    log_seen: usize,
    show_log: bool,
    outcome: Option<Outcome>,
    // dialogs
    confirm: Option<(PathBuf, DiskInfo)>,
    drop_choice: Option<PathBuf>,
    settings_open: bool,
    // settings
    verbose: bool,
    debug_log: bool,
    check_updates: bool,
    upd: Arc<Mutex<UpdState>>,
    upd_job: Option<Arc<Job>>,
    upd_done: Arc<Mutex<Option<Result<PathBuf, String>>>>,
    upd_open: bool,
    admin: bool,
}

fn size_str(b: u64) -> String {
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} bytes")
    } else if v >= 100.0 {
        format!("{v:.0} {}", units[u])
    } else {
        format!("{v:.1} {}", units[u])
    }
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s == 0 {
        return "under a second".into();
    }
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

fn disk_icon(d: &DiskInfo) -> Icon {
    match d.bus.as_str() {
        "SD" | "MMC" => Icon::SdCard,
        "USB" => Icon::Usb,
        _ if d.removable => Icon::Usb,
        _ => Icon::Drive,
    }
}

fn disk_title(d: &DiskInfo) -> String {
    if d.model.trim().is_empty() {
        format!("Disk {}", d.number)
    } else {
        d.model.clone()
    }
}

fn disk_detail(d: &DiskInfo) -> String {
    let mut s = format!("{}  ·  {}", size_str(d.size), d.bus);
    if !d.volumes.is_empty() {
        s += &format!("  ·  {}", d.volumes.join(", "));
    }
    s
}

fn shrink_plan(extract: bool, expand: bool, compress: bool, copy: bool) -> Vec<&'static str> {
    let mut p = Vec::new();
    if extract {
        p.push("Extracting the image");
    }
    p.push("Reading the image");
    p.push("Checking the filesystem");
    if expand {
        p.push("Adding the first-boot expand script");
    }
    if copy {
        p.push("Copying the image");
    }
    p.extend([
        "Shrinking the filesystem",
        "Zeroing free space",
        "Shrinking the partition",
        "Trimming the image file",
    ]);
    if compress {
        p.push("Compressing");
    }
    p
}

const IMAGE_EXTS: &[&str] = &[
    "img", "bin", "raw", "iso", "dd", "gz", "xz", "zst", "zip", "vhd", "vhdx", "vdi", "vmdk", "e01",
];

fn pick_image(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("Disk images", IMAGE_EXTS)
        .add_filter("All files", &["*"])
        .pick_file()
}

fn show_in_folder(p: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", p.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = p;
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext, initial: Option<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        let mut app = App {
            screen: Screen::Home,
            sh_image: None,
            sh_expand: false,
            sh_comp: Compression::None,
            sh_repair: false,
            sh_parallel: true,
            sh_adv: false,
            wr_image: None,
            wr_disk: None,
            wr_verify: true,
            wr_eject: false,
            bk_disk: None,
            bk_used_only: true,
            bk_shrink: false,
            bk_comp: Compression::None,
            bk_verify: false,
            vf_image: None,
            vf_disk: None,
            vf_md5: false,
            vf_sha1: false,
            vf_sha256: true,
            disks: Vec::new(),
            show_internal: false,
            last_scan: -10.0,
            job: None,
            job_title: String::new(),
            job_icon: Icon::Shrink,
            job_from: Screen::Home,
            job_plan: Vec::new(),
            success: Arc::new(Mutex::new(None)),
            log: Vec::new(),
            log_seen: 0,
            show_log: false,
            outcome: None,
            confirm: None,
            drop_choice: initial,
            settings_open: false,
            verbose: false,
            debug_log: false,
            check_updates: true,
            upd: Arc::new(Mutex::new(UpdState::Idle)),
            upd_job: None,
            upd_done: Arc::new(Mutex::new(None)),
            upd_open: false,
            admin: crate::disk::is_admin(),
        };
        app.load_settings();
        app.refresh_disks();
        if app.check_updates {
            app.check_for_update(&cc.egui_ctx);
        }
        app
    }

    // ------------------------------------------------------------ settings
    fn settings_path() -> Option<PathBuf> {
        let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("XDG_CONFIG_HOME"))?;
        Some(PathBuf::from(base).join("diskman").join("settings.ini"))
    }

    fn load_settings(&mut self) {
        let Some(p) = Self::settings_path() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(p) else {
            return;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let on = v.trim() == "1";
            match k.trim() {
                "check_updates" => self.check_updates = on,
                "verbose" => self.verbose = on,
                "debug_log" => self.debug_log = on,
                _ => {}
            }
        }
    }

    fn save_settings(&self) {
        let Some(p) = Self::settings_path() else {
            return;
        };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let b = |x: bool| if x { "1" } else { "0" };
        let _ = std::fs::write(
            p,
            format!(
                "check_updates={}\nverbose={}\ndebug_log={}\n",
                b(self.check_updates),
                b(self.verbose),
                b(self.debug_log)
            ),
        );
    }

    // ------------------------------------------------------------ updates
    fn check_for_update(&mut self, ctx: &egui::Context) {
        if matches!(*self.upd.lock().unwrap(), UpdState::Checking) {
            return;
        }
        *self.upd.lock().unwrap() = UpdState::Checking;
        let (slot, ctx) = (self.upd.clone(), ctx.clone());
        std::thread::spawn(move || {
            let st = match crate::update::check() {
                Ok(Some(r)) => UpdState::Available(r),
                Ok(None) => UpdState::UpToDate,
                Err(e) => UpdState::Failed(format!("{e:#}")),
            };
            *slot.lock().unwrap() = st;
            ctx.request_repaint();
        });
    }

    fn start_update(&mut self, rel: crate::update::Release) {
        let job = Job::new();
        self.upd_job = Some(job.clone());
        *self.upd_done.lock().unwrap() = None;
        self.upd_open = true;
        let done = self.upd_done.clone();
        std::thread::spawn(move || {
            let rep = JobReporter::new(job.clone());
            let r = crate::update::install(&rel, &rep).map_err(|e| format!("{e:#}"));
            *done.lock().unwrap() = Some(r);
            job.state.lock().unwrap().finished = Some(Ok(String::new()));
        });
    }

    fn update_banner(&mut self, ui: &mut Ui) {
        let st = self.upd.lock().unwrap().clone();
        let UpdState::Available(rel) = st else { return };
        let running = self.running();
        egui::Frame::new()
            .fill(ACCENT_SOFT)
            .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.35)))
            .corner_radius(egui::CornerRadius::same(R_CARD))
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    icon_badge(ui, Icon::Backup, 38.0, Color32::WHITE, ACCENT);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!("diskman {} is available", rel.version()))
                                .font(semibold(15.0)),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "You have {}.",
                                    crate::update::current_version()
                                ))
                                .color(MUTED)
                                .size(13.0),
                            );
                            if !rel.page_url.is_empty() && link(ui, "What's new").clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&rel.page_url));
                            }
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Update now", Kind::Primary, !running).clicked() {
                            self.start_update(rel.clone());
                        }
                    });
                });
            });
        ui.add_space(10.0);
    }

    fn ui_update_dialog(&mut self, ctx: &egui::Context) {
        if !self.upd_open {
            return;
        }
        let done = self.upd_done.lock().unwrap().clone();
        let version = match &*self.upd.lock().unwrap() {
            UpdState::Available(r) => r.version().to_string(),
            _ => String::new(),
        };
        let mut close = false;
        egui::Modal::new(egui::Id::unique("update")).frame(modal_frame()).show(ctx, |ui| {
            ui.set_width(420.0);
            match &done {
                None => {
                    ui.label(RichText::new(format!("Updating to diskman {version}")).font(semibold(19.0)));
                    ui.add_space(10.0);
                    let (stage, d, t) = self
                        .upd_job
                        .as_ref()
                        .map(|j| {
                            let s = j.state.lock().unwrap();
                            (s.stage.clone(), s.done, s.total)
                        })
                        .unwrap_or_default();
                    ui.label(RichText::new(if stage.is_empty() { "Starting…".into() } else { stage }).color(MUTED));
                    ui.add_space(6.0);
                    progress_bar(ui, (t > 0).then(|| d as f32 / t as f32), ACCENT);
                    ui.add_space(4.0);
                    if t > 0 {
                        ui.label(RichText::new(format!("{} of {}", size_str(d), size_str(t))).color(MUTED).size(12.5));
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Cancel", Kind::Secondary, true).clicked() {
                            if let Some(j) = &self.upd_job {
                                j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    });
                }
                Some(Ok(exe)) => {
                    ui.horizontal(|ui| {
                        icon_badge(ui, Icon::Check, 40.0, SUCCESS, SUCCESS_SOFT);
                        ui.label(RichText::new(format!("diskman {version} is installed")).font(semibold(19.0)));
                    });
                    ui.add_space(8.0);
                    ui.label("Restart diskman to start using it. If you choose Later, the new version opens next time.");
                    ui.add_space(14.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Restart now", Kind::Primary, true).clicked() {
                            crate::update::restart(exe);
                        }
                        if button(ui, "Later", Kind::Secondary, true).clicked() {
                            close = true;
                            *self.upd.lock().unwrap() = UpdState::Installed(version.clone());
                        }
                    });
                }
                Some(Err(e)) => {
                    ui.horizontal(|ui| {
                        icon_badge(ui, Icon::Alert, 40.0, DANGER, DANGER_SOFT);
                        ui.label(RichText::new("The update didn't finish").font(semibold(19.0)));
                    });
                    ui.add_space(8.0);
                    ui.label(if e == "cancelled" {
                        "You cancelled it. Nothing was changed.".to_string()
                    } else {
                        "Nothing was changed; you're still on the current version.".to_string()
                    });
                    if e != "cancelled" {
                        ui.add_space(6.0);
                        egui::Frame::new().fill(DANGER_SOFT).corner_radius(egui::CornerRadius::same(R_CTRL)).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(e).color(DANGER).size(12.5));
                        });
                    }
                    ui.add_space(14.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Close", Kind::Primary, true).clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        if close {
            self.upd_open = false;
            self.upd_job = None;
        }
    }

    fn refresh_disks(&mut self) {
        let mut d = list_disks().unwrap_or_default();
        if std::env::var_os("DISKMAN_DEMO_DISKS").is_some() {
            let mk = |n: u32,
                      model: &str,
                      size: u64,
                      bus: &str,
                      vols: &[&str],
                      removable: bool,
                      system: bool| DiskInfo {
                path: format!(r"\\.\PhysicalDrive{n}"),
                number: n,
                size,
                sector: 512,
                model: model.into(),
                bus: bus.into(),
                removable,
                system,
                volumes: vols.iter().map(|s| s.to_string()).collect(),
            };
            d.push(mk(
                0,
                "Samsung SSD 980 PRO",
                1_000_204_886_016,
                "NVMe",
                &["C:"],
                false,
                true,
            ));
            d.push(mk(
                2,
                "SanDisk Ultra microSDXC",
                31_914_983_424,
                "SD",
                &["E:", "F:"],
                true,
                false,
            ));
            d.push(mk(
                3,
                "Kingston DataTraveler 3.0",
                15_502_147_584,
                "USB",
                &["G:"],
                true,
                false,
            ));
        }
        self.disks = d;
        for sel in [&mut self.wr_disk, &mut self.bk_disk, &mut self.vf_disk] {
            if sel
                .as_ref()
                .is_some_and(|p| !self.disks.iter().any(|d| &d.path == p))
            {
                *sel = None;
            }
        }
    }

    fn disk(&self, path: &Option<String>) -> Option<DiskInfo> {
        path.as_ref()
            .and_then(|p| self.disks.iter().find(|d| &d.path == p))
            .cloned()
    }

    fn running(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|j| j.state.lock().unwrap().finished.is_none())
    }

    fn start<F>(
        &mut self,
        title: &str,
        icon: Icon,
        plan: Vec<&'static str>,
        logfile: Option<PathBuf>,
        f: F,
    ) where
        F: FnOnce(&JobReporter) -> anyhow::Result<Success> + Send + 'static,
    {
        let job = Job::new();
        self.job = Some(job.clone());
        self.job_title = title.into();
        self.job_icon = icon;
        self.job_plan = plan;
        self.job_from = self.screen;
        self.log.clear();
        self.log_seen = 0;
        self.show_log = false;
        self.screen = Screen::Running;
        *self.success.lock().unwrap() = None;
        let mut rep = JobReporter::new(job.clone());
        rep.verbose = self.verbose;
        if let Some(p) = logfile {
            if let Ok(f) = std::fs::File::create(&p) {
                rep.logfile = Some(Mutex::new(f));
                rep.info(&format!("Debug log: {}", p.display()));
            }
        }
        let slot = self.success.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&rep)));
            let r = match r {
                Ok(Ok(mut s)) => {
                    s.message = if s.message.is_empty() {
                        format!("Took {}.", fmt_dur(started.elapsed()))
                    } else {
                        format!("{}\nTook {}.", s.message, fmt_dur(started.elapsed()))
                    };
                    *slot.lock().unwrap() = Some(s);
                    Ok(String::new())
                }
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(_) => Err("diskman hit an internal error. Please report it on GitHub with the details below.".into()),
            };
            if let Err(e) = &r {
                rep.info(&format!("ERROR: {e}"));
            }
            job.state.lock().unwrap().finished = Some(r);
        });
    }

    fn pump(&mut self) {
        let Some(job) = &self.job else { return };
        let mut st = job.state.lock().unwrap();
        if st.lines.len() > self.log_seen {
            self.log.extend(st.lines[self.log_seen..].iter().cloned());
            self.log_seen = st.lines.len();
        }
        if let Some(r) = st.finished.take() {
            drop(st);
            let data = self.success.lock().unwrap().take().unwrap_or_default();
            self.outcome = Some(match r {
                Ok(_) => Outcome {
                    ok: true,
                    from: self.job_from,
                    data,
                    error: String::new(),
                },
                Err(e) => Outcome {
                    ok: false,
                    from: self.job_from,
                    data,
                    error: if e == "cancelled" || e.starts_with("cancelled") {
                        "The operation was cancelled.".into()
                    } else {
                        e
                    },
                },
            });
            self.job = None;
            self.screen = Screen::Done;
            self.refresh_disks();
        }
    }

    // ------------------------------------------------------------ actions
    fn do_shrink(&mut self) {
        let Some(img) = &self.sh_image else { return };
        let input = img.path.clone();
        let stem = input
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "image".into());
        let stem = stem.trim_end_matches(".img").to_string();
        let Some(out) = rfd::FileDialog::new()
            .set_title("Save the shrunk image as")
            .set_directory(input.parent().unwrap_or(Path::new(".")))
            .set_file_name(format!("{stem}-shrunk.img"))
            .add_filter("Disk image", &["img"])
            .save_file()
        else {
            return;
        };
        let raw = img
            .summary()
            .and_then(|r| r.ok())
            .map(|s| s.is_raw())
            .unwrap_or(true);
        let opts = ShrinkOptions {
            input: input.clone(),
            output: Some(out.clone()),
            autoexpand: self.sh_expand,
            repair: self.sh_repair,
            compression: self.sh_comp,
            parallel: self.sh_parallel,
            level: None,
            verbose: self.verbose,
            debug_log: self.debug_log,
            overwrite: true,
        };
        let logfile = self.debug_log.then(|| out.with_file_name("diskman.log"));
        let plan = shrink_plan(
            !raw,
            self.sh_expand,
            self.sh_comp != Compression::None,
            true,
        );
        self.start("Shrinking image", Icon::Shrink, plan, logfile, move |rep| {
            let mut o = opts;
            let mut tmp = None;
            if !raw {
                rep.stage("Extracting the image");
                let t = out.with_file_name(format!("{stem}.diskman-extract.img"));
                imager::convert_to_raw(&input, &t, rep)?;
                o.input = t.clone();
                tmp = Some(t);
            }
            let r = pishrink::run(&o, rep);
            if let Some(t) = tmp {
                let _ = std::fs::remove_file(t);
            }
            let r = r?;
            Ok(Success {
                title: "Your image is ready".into(),
                message: "Saved as a new file. The original image was not changed.".into(),
                path: Some(r.path),
                sizes: Some((r.before, r.after)),
                hashes: vec![],
            })
        });
    }

    fn do_write(&mut self, image: PathBuf, disk: DiskInfo) {
        let opts = WriteOptions {
            verify: self.wr_verify,
            hashes: vec![HashKind::Sha256],
            eject: self.wr_eject,
        };
        let mut plan = vec!["Preparing the disk", "Writing"];
        if opts.verify {
            plan.push("Verifying");
        }
        if opts.eject {
            plan.push("Ejecting");
        }
        self.start("Writing image", Icon::Write, plan, None, move |rep| {
            let h = imager::write_image(&image, &disk, &opts, rep)?;
            let name = image
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            Ok(Success {
                title: if opts.verify {
                    "Written and verified".into()
                } else {
                    "Image written".into()
                },
                message: format!(
                    "{} now holds {}.{}",
                    disk_title(&disk),
                    name,
                    if opts.eject {
                        " It has been ejected and can be removed."
                    } else {
                        ""
                    }
                ),
                path: None,
                sizes: None,
                hashes: h
                    .into_iter()
                    .map(|(k, v)| (format!("{k} of written data"), v))
                    .collect(),
            })
        });
    }

    fn do_backup(&mut self) {
        let Some(disk) = self.disk(&self.bk_disk) else {
            return;
        };
        let date = {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0) as i64;
            let days = secs.div_euclid(86400);
            // civil-from-days (Howard Hinnant)
            let z = days + 719468;
            let era = z.div_euclid(146097);
            let doe = z - era * 146097;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
            format!("{y:04}-{m:02}-{d:02}")
        };
        let base: String = disk_title(&disk)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let ext = match (self.bk_shrink, self.bk_comp) {
            (_, Compression::Gzip) => "img.gz",
            (_, Compression::Xz) => "img.xz",
            _ => "img",
        };
        let Some(mut out) = rfd::FileDialog::new()
            .set_title("Save the disk image as")
            .set_file_name(format!("{base}-{date}.{ext}"))
            .add_filter("Disk image", &["img", "gz", "xz"])
            .save_file()
        else {
            return;
        };
        let shrink = self.bk_shrink;
        let comp = self.bk_comp;
        if !shrink
            && comp != Compression::None
            && out.extension().and_then(|e| e.to_str()) != Some(comp.ext())
        {
            out = PathBuf::from(format!("{}.{}", out.display(), comp.ext()));
        }
        let ropts = ReadOptions {
            allocated_only: self.bk_used_only || shrink,
            compression: if shrink { Compression::None } else { comp },
            hashes: vec![],
            verify: self.bk_verify && !shrink && comp == Compression::None,
        };
        let sopts = ShrinkOptions {
            input: PathBuf::new(),
            output: Some(out.clone()),
            autoexpand: self.sh_expand,
            repair: self.sh_repair,
            compression: comp,
            parallel: true,
            level: None,
            verbose: self.verbose,
            debug_log: false,
            overwrite: true,
        };
        let mut plan = vec!["Reading the disk"];
        if shrink {
            // read_and_shrink shrinks the freshly read file in place: no copy step
            plan.extend(shrink_plan(
                false,
                sopts.autoexpand,
                comp != Compression::None,
                false,
            ));
        } else if ropts.verify {
            plan.push("Verifying");
        }
        self.start("Backing up disk", Icon::Backup, plan, None, move |rep| {
            if shrink {
                let _ = &ropts;
                let r = pishrink::read_and_shrink(&disk, &out, &sopts, rep)?;
                Ok(Success {
                    title: "Backup saved".into(),
                    message: format!("{} was saved and shrunk.", disk_title(&disk)),
                    path: Some(r.path),
                    sizes: Some((r.before, r.after)),
                    hashes: vec![],
                })
            } else {
                imager::read_disk(&disk, &out, &ropts, rep)?;
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                Ok(Success {
                    title: "Backup saved".into(),
                    message: format!("{} was saved ({}).", disk_title(&disk), size_str(size)),
                    path: Some(out),
                    sizes: None,
                    hashes: vec![],
                })
            }
        });
    }

    fn do_checksums(&mut self) {
        let mut kinds = Vec::new();
        if self.vf_md5 {
            kinds.push(HashKind::Md5);
        }
        if self.vf_sha1 {
            kinds.push(HashKind::Sha1);
        }
        if self.vf_sha256 {
            kinds.push(HashKind::Sha256);
        }
        if kinds.is_empty() {
            kinds.push(HashKind::Sha256);
        }
        if let Some(img) = &self.vf_image {
            let p = img.path.clone();
            self.start(
                "Calculating checksums",
                Icon::Verify,
                vec!["Reading the image"],
                None,
                move |rep| {
                    rep.stage("Reading the image");
                    let h = imager::hash_image(&p, &kinds, rep)?;
                    Ok(Success {
                        title: "Checksums".into(),
                        message: format!(
                            "Of the disk content in {}.",
                            p.file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default()
                        ),
                        hashes: h.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                        ..Default::default()
                    })
                },
            );
        } else if let Some(d) = self.disk(&self.vf_disk) {
            self.start(
                "Calculating checksums",
                Icon::Verify,
                vec!["Reading the disk"],
                None,
                move |rep| {
                    rep.stage("Reading the disk");
                    let h = imager::hash_disk(&d, &kinds, rep)?;
                    Ok(Success {
                        title: "Checksums".into(),
                        message: format!("Of the whole disk {}.", disk_title(&d)),
                        hashes: h.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                        ..Default::default()
                    })
                },
            );
        }
    }

    fn do_compare(&mut self) {
        let (Some(img), Some(d)) = (&self.vf_image, self.disk(&self.vf_disk)) else {
            return;
        };
        let p = img.path.clone();
        self.start(
            "Comparing image and disk",
            Icon::Verify,
            vec!["Verifying"],
            None,
            move |rep| {
                imager::verify_disk(&p, &d, rep)?;
                Ok(Success {
                    title: "They match".into(),
                    message: format!(
                        "{} holds exactly the content of {}.",
                        disk_title(&d),
                        p.file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    ),
                    ..Default::default()
                })
            },
        );
    }

    // ------------------------------------------------------------ screens
    fn ui_home(&mut self, ui: &mut Ui, avail_h: f32) {
        ui.add_space(((avail_h - 560.0) / 2.0).clamp(0.0, 120.0));
        title(
            ui,
            "What would you like to do?",
            "Pick a task, or drop an image file anywhere on this window.",
        );
        if self.check_updates {
            self.update_banner(ui);
        }
        ui.add_space(6.0);
        let gap = 16.0;
        let w = (ui.available_width() - gap) / 2.0;
        let sz = vec2(w, 172.0);
        let cards = [
            (
                Screen::Shrink,
                Icon::Shrink,
                "Shrink an image",
                "Make a Raspberry Pi image as small as possible, optionally growing back to fill the card on first boot.",
            ),
            (
                Screen::Write,
                Icon::Write,
                "Write to a disk",
                "Flash an image to an SD card or USB drive. Accepts .img, .zip, .xz, .gz, VHD, VMDK and more.",
            ),
            (
                Screen::Backup,
                Icon::Backup,
                "Back up a disk",
                "Save an SD card or USB drive as an image file, optionally shrunk and compressed.",
            ),
            (
                Screen::Verify,
                Icon::Verify,
                "Verify & checksum",
                "Check that a disk matches an image, or calculate MD5, SHA-1 and SHA-256.",
            ),
        ];
        for row in cards.chunks(2) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (scr, icon, t, d) in row {
                    if action_card(ui, sz, *icon, t, d).clicked() {
                        self.screen = *scr;
                    }
                }
            });
            ui.add_space(gap - 8.0);
        }
        ui.add_space(18.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(format!(
                    "diskman {} · free software (GPL-3.0)",
                    env!("CARGO_PKG_VERSION")
                ))
                .color(FAINT)
                .size(12.0),
            );
        });
    }

    fn image_card(&mut self, ui: &mut Ui, which: Screen, hovering: bool, subtitle: &str) {
        card(ui, |ui| {
            section_label(ui, "Image");
            let slot = match which {
                Screen::Shrink => &mut self.sh_image,
                Screen::Write => &mut self.wr_image,
                _ => &mut self.vf_image,
            };
            match slot {
                None => {
                    if drop_zone(ui, "Choose an image…", subtitle, hovering) {
                        if let Some(p) = pick_image("Choose an image") {
                            *slot = Some(Picked::new(p, ui.ctx()));
                        }
                    }
                }
                Some(img) => {
                    let mut change = false;
                    ui.horizontal(|ui| {
                        icon_badge(ui, Icon::File, 44.0, ACCENT, ACCENT_SOFT);
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width() - 90.0);
                            ui.add(
                                egui::Label::new(RichText::new(img.name()).font(semibold(15.5)))
                                    .truncate(),
                            );
                            let dir = img
                                .path
                                .parent()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default();
                            ui.add(
                                egui::Label::new(RichText::new(dir).color(MUTED).size(12.5))
                                    .truncate(),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if link(ui, "Change").clicked() {
                                change = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    let info = img.summary();
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        match &info {
                            None => {
                                chip(ui, "Analyzing…", MUTED, Color32::from_rgb(0xEE, 0xF1, 0xF4))
                            }
                            Some(Err(e)) => chip(
                                ui,
                                &format!("Can't read this file: {e}"),
                                DANGER,
                                DANGER_SOFT,
                            ),
                            Some(Ok(s)) => {
                                let neutral = Color32::from_rgb(0xEE, 0xF1, 0xF4);
                                chip(ui, &size_str(s.file_size), TEXT, neutral);
                                if !s.is_raw() {
                                    chip(ui, &s.format, TEXT, neutral);
                                }
                                if let Some(t) = &s.table {
                                    chip(ui, t, TEXT, neutral);
                                }
                                if let Some(fs) = &s.fs {
                                    chip(
                                        ui,
                                        &format!(
                                            "ext4 root · {} used of {}",
                                            size_str(fs.used),
                                            size_str(fs.size)
                                        ),
                                        TEXT,
                                        neutral,
                                    );
                                }
                                if which == Screen::Shrink {
                                    if let Some(e) = s.shrink_estimate {
                                        chip(
                                            ui,
                                            &format!("≈ {} after shrinking", size_str(e)),
                                            SUCCESS,
                                            SUCCESS_SOFT,
                                        );
                                    }
                                }
                            }
                        }
                    });
                    if which == Screen::Shrink {
                        if let Some(Ok(s)) = &info {
                            if s.fs.is_none() && s.is_raw() {
                                ui.add_space(6.0);
                                notice(
                                    ui,
                                    Icon::Alert,
                                    "No Linux (ext2/3/4) partition at the end of this image, so it can't be shrunk.",
                                    WARN,
                                    WARN_SOFT,
                                );
                            } else if !s.is_raw() {
                                ui.add_space(6.0);
                                notice(
                                    ui,
                                    Icon::Alert,
                                    "This is a compressed or virtual-disk image. diskman will extract it first (needs some free space).",
                                    ACCENT,
                                    ACCENT_SOFT,
                                );
                            }
                        }
                    }
                    if change {
                        if let Some(p) = pick_image("Choose an image") {
                            *slot = Some(Picked::new(p, ui.ctx()));
                        }
                    }
                }
            }
        });
    }

    fn disk_list(&mut self, ui: &mut Ui, which: Screen, image_size: Option<u64>) {
        let sel = match which {
            Screen::Write => self.wr_disk.clone(),
            Screen::Backup => self.bk_disk.clone(),
            _ => self.vf_disk.clone(),
        };
        let mut new_sel = sel.clone();
        let visible: Vec<DiskInfo> = self
            .disks
            .iter()
            .filter(|d| {
                (self.show_internal && !(which == Screen::Write && d.system)) || d.is_safe_target()
            })
            .cloned()
            .collect();
        if !self.admin {
            notice(
                ui,
                Icon::Alert,
                "diskman is not running as administrator, so it can't see disks. Restart it and accept the Windows prompt.",
                WARN,
                WARN_SOFT,
            );
            ui.add_space(6.0);
        }
        if visible.is_empty() {
            let w = ui.available_width();
            let (r, _) = ui.allocate_exact_size(vec2(w, 84.0), Sense::hover());
            ui.painter().rect_filled(
                r,
                egui::CornerRadius::same(R_CTRL + 2),
                Color32::from_rgb(0xF8, 0xFA, 0xFB),
            );
            paint_icon(
                ui.painter(),
                egui::Rect::from_center_size(r.center() - vec2(0.0, 14.0), vec2(26.0, 26.0)),
                Icon::SdCard,
                FAINT,
            );
            ui.painter().text(
                r.center() + vec2(0.0, 18.0),
                egui::Align2::CENTER_CENTER,
                "Insert an SD card or USB drive — it will appear here",
                regular(13.5),
                MUTED,
            );
        }
        for d in &visible {
            let warn = if d.system {
                Some("Windows is installed on this disk")
            } else if image_size.is_some_and(|s| s > d.size) {
                Some("Too small for this image")
            } else if !d.is_safe_target() {
                Some("Internal drive")
            } else {
                None
            };
            let selected = sel.as_deref() == Some(d.path.as_str());
            if disk_row(
                ui,
                disk_icon(d),
                &disk_title(d),
                &disk_detail(d),
                selected,
                warn,
            )
            .clicked()
            {
                new_sel = if selected && which == Screen::Verify {
                    None
                } else {
                    Some(d.path.clone())
                };
            }
            ui.add_space(2.0);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let label = if self.show_internal {
                "Hide internal drives"
            } else {
                "Show internal drives"
            };
            if link(ui, label).clicked() {
                self.show_internal = !self.show_internal;
            }
            ui.label(RichText::new("·").color(FAINT));
            if link(ui, "Refresh").clicked() {
                self.refresh_disks();
            }
        });
        match which {
            Screen::Write => self.wr_disk = new_sel,
            Screen::Backup => self.bk_disk = new_sel,
            _ => self.vf_disk = new_sel,
        }
    }

    fn ui_shrink(&mut self, ui: &mut Ui, hovering: bool) {
        title(
            ui,
            "Shrink an image",
            "Makes a Raspberry Pi or Linux image as small as possible. Your original file is never changed.",
        );
        self.image_card(
            ui,
            Screen::Shrink,
            hovering,
            ".img files work best. Compressed images are extracted first.",
        );
        ui.add_space(12.0);
        card(ui, |ui| {
            section_label(ui, "Options");
            toggle_row(
                ui,
                &mut self.sh_expand,
                "Grow back to fill the SD card on first boot",
                "Adds PiShrink's one-time resize script to the image. Leave off to keep the image exactly as it is.",
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 230.0);
                    ui.label("Compress the result");
                    ui.label(RichText::new("Smaller file. Raspberry Pi Imager, Etcher and diskman can write it directly.").color(MUTED).size(12.5));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    segmented(ui, &mut self.sh_comp, &[(Compression::None, "Off"), (Compression::Gzip, "gzip"), (Compression::Xz, "xz")]);
                });
            });
            ui.add_space(8.0);
            let label = if self.sh_adv {
                "Hide advanced options"
            } else {
                "Advanced options"
            };
            if link(ui, label).clicked() {
                self.sh_adv = !self.sh_adv;
            }
            if self.sh_adv {
                ui.add_space(6.0);
                toggle_row(
                    ui,
                    &mut self.sh_repair,
                    "Try harder to repair a damaged filesystem",
                    "Falls back to the backup superblock (PiShrink -r).",
                );
                toggle_row(
                    ui,
                    &mut self.sh_parallel,
                    "Use all CPU cores for compression",
                    "PiShrink -a.",
                );
                toggle_row(ui, &mut self.verbose, "Detailed log", "PiShrink -v.");
                toggle_row(
                    ui,
                    &mut self.debug_log,
                    "Save a debug log file next to the result",
                    "PiShrink -d. Writes diskman.log.",
                );
            }
        });
        ui.add_space(24.0);
    }

    fn ui_write(&mut self, ui: &mut Ui, hovering: bool) {
        title(
            ui,
            "Write an image to a disk",
            "Everything on the disk you choose will be replaced.",
        );
        self.image_card(
            ui,
            Screen::Write,
            hovering,
            ".img .iso .zip .gz .xz .zst · VHD VHDX VDI VMDK E01",
        );
        ui.add_space(12.0);
        let img_size = self
            .wr_image
            .as_ref()
            .and_then(|i| i.summary())
            .and_then(|r| r.ok())
            .and_then(|s| s.disk_size);
        card(ui, |ui| {
            section_label(ui, "Destination");
            self.disk_list(ui, Screen::Write, img_size);
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            section_label(ui, "Options");
            toggle_row(
                ui,
                &mut self.wr_verify,
                "Verify after writing",
                "Reads the disk back and compares it with the image.",
            );
            toggle_row(
                ui,
                &mut self.wr_eject,
                "Eject when finished",
                "So you can pull the card out right away.",
            );
        });
        ui.add_space(24.0);
    }

    fn ui_backup(&mut self, ui: &mut Ui) {
        title(
            ui,
            "Back up a disk",
            "Save an SD card or USB drive as an image file.",
        );
        card(ui, |ui| {
            section_label(ui, "Disk to back up");
            self.disk_list(ui, Screen::Backup, None);
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            section_label(ui, "Options");
            toggle_row(
                ui,
                &mut self.bk_used_only,
                "Skip empty space after the last partition",
                "The image is only as large as the partitions on the disk.",
            );
            toggle_row(
                ui,
                &mut self.bk_shrink,
                "Shrink the image (PiShrink)",
                "Read and shrink in one go, with no extra copy.",
            );
            if self.bk_shrink {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.vertical(|ui| {
                        toggle_row(
                            ui,
                            &mut self.sh_expand,
                            "Grow back to fill the SD card on first boot",
                            "Adds PiShrink's one-time resize script to the image.",
                        );
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 230.0);
                    ui.label("Compress the image");
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    segmented(
                        ui,
                        &mut self.bk_comp,
                        &[
                            (Compression::None, "Off"),
                            (Compression::Gzip, "gzip"),
                            (Compression::Xz, "xz"),
                        ],
                    );
                });
            });
            ui.add_space(6.0);
            if !self.bk_shrink && self.bk_comp == Compression::None {
                toggle_row(
                    ui,
                    &mut self.bk_verify,
                    "Verify after reading",
                    "Compares the saved file with the disk.",
                );
            }
        });
        ui.add_space(24.0);
    }

    fn ui_verify(&mut self, ui: &mut Ui, hovering: bool) {
        title(
            ui,
            "Verify & checksum",
            "Compare a disk with an image, or calculate checksums of either.",
        );
        self.image_card(ui, Screen::Verify, hovering, "Any supported image format");
        ui.add_space(12.0);
        card(ui, |ui| {
            section_label(ui, "Disk (optional)");
            self.disk_list(ui, Screen::Verify, None);
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            section_label(ui, "Checksums");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                for (v, l) in [
                    (&mut self.vf_md5, "MD5"),
                    (&mut self.vf_sha1, "SHA-1"),
                    (&mut self.vf_sha256, "SHA-256"),
                ] {
                    ui.horizontal(|ui| {
                        switch(ui, v);
                        ui.label(l);
                    });
                }
            });
        });
        ui.add_space(24.0);
    }

    /// The sticky action bar at the bottom of each task screen.
    fn ui_actions(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (hint, _) = match self.screen {
                Screen::Shrink => {
                    let ok = self
                        .sh_image
                        .as_ref()
                        .and_then(|i| i.summary())
                        .is_some_and(|r| r.is_ok_and(|s| s.fs.is_some() || !s.is_raw()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(ui, "Shrink…", Kind::Primary, ok, 150.0).clicked() {
                            self.do_shrink();
                        }
                        let hint = if self.sh_image.is_none() {
                            "Choose an image to continue"
                        } else if ok {
                            "Next you'll choose where to save the shrunk image"
                        } else {
                            ""
                        };
                        ui.label(RichText::new(hint).color(FAINT));
                    });
                    ("", ())
                }
                Screen::Write => {
                    let disk = self.disk(&self.wr_disk);
                    let ok = self.wr_image.is_some() && disk.is_some();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(ui, "Write…", Kind::Primary, ok, 150.0).clicked() {
                            if let (Some(i), Some(d)) = (&self.wr_image, disk.clone()) {
                                self.confirm = Some((i.path.clone(), d));
                            }
                        }
                        let hint = match (&self.wr_image, &disk) {
                            (None, _) => "Choose an image to continue".to_string(),
                            (_, None) => "Choose the disk to write to".to_string(),
                            (_, Some(d)) => format!("Will erase {}", disk_title(d)),
                        };
                        ui.label(RichText::new(hint).color(FAINT));
                    });
                    ("", ())
                }
                Screen::Backup => {
                    let ok = self.disk(&self.bk_disk).is_some();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(ui, "Save image…", Kind::Primary, ok, 150.0).clicked() {
                            self.do_backup();
                        }
                        ui.label(
                            RichText::new(if ok {
                                "Next you'll choose where to save it"
                            } else {
                                "Choose the disk to back up"
                            })
                            .color(FAINT),
                        );
                    });
                    ("", ())
                }
                Screen::Verify => {
                    let has_img = self.vf_image.is_some();
                    let has_disk = self.disk(&self.vf_disk).is_some();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(
                            ui,
                            "Compare with disk",
                            Kind::Primary,
                            has_img && has_disk,
                            0.0,
                        )
                        .clicked()
                        {
                            self.do_compare();
                        }
                        let label = if has_img || !has_disk {
                            "Checksum the image"
                        } else {
                            "Checksum the disk"
                        };
                        if button_sized(ui, label, Kind::Secondary, has_img || has_disk, 0.0)
                            .clicked()
                        {
                            self.do_checksums();
                        }
                    });
                    ("", ())
                }
                _ => ("", ()),
            };
            let _ = hint;
        });
    }

    fn ui_running(&mut self, ui: &mut Ui) {
        let Some(job) = self.job.clone() else { return };
        let st = job.state.lock().unwrap();
        let (stage, stages, done, total, started) = (
            st.stage.clone(),
            st.stages.clone(),
            st.done,
            st.total,
            st.stage_started,
        );
        drop(st);
        let cancelling = job.cancel.load(std::sync::atomic::Ordering::Relaxed);
        ui.add_space(24.0);
        card(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                icon_badge(ui, self.job_icon, 52.0, ACCENT, ACCENT_SOFT);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&self.job_title).font(semibold(21.0)));
                    ui.label(
                        RichText::new(if cancelling {
                            "Cancelling…".to_string()
                        } else {
                            stage.clone()
                        })
                        .color(MUTED),
                    );
                });
            });
            ui.add_space(14.0);
            let step_frac = if total > 0 {
                (done as f64 / total as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let plan = self.job_plan.clone();
            let matches = |p: &str, s: &str| s.to_lowercase().starts_with(&p.to_lowercase());
            let reported: Vec<Option<usize>> = stages
                .iter()
                .map(|s| plan.iter().position(|p| matches(p, s)))
                .collect();
            let cur = reported.iter().rev().flatten().next().copied();
            let frac = match cur {
                Some(c) if !plan.is_empty() => Some((c as f32 + step_frac) / plan.len() as f32),
                _ if total > 0 => Some(step_frac),
                _ => None,
            };
            progress_bar(ui, frac, ACCENT);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if let Some(f) = frac {
                    ui.label(RichText::new(format!("{:.0}%", f * 100.0)).font(semibold(13.0)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if total > 0 {
                        if let Some(t) = started {
                            let secs = t.elapsed().as_secs_f64();
                            if secs > 3.0 && step_frac > 0.02 && step_frac < 0.99 {
                                let eta = secs / step_frac as f64 - secs;
                                ui.label(
                                    RichText::new(format!(
                                        "this step: about {} left",
                                        fmt_dur(Duration::from_secs_f64(eta))
                                    ))
                                    .color(MUTED),
                                );
                            }
                        }
                    }
                });
            });
            ui.add_space(12.0);
            let reached: std::collections::HashSet<usize> =
                reported.iter().flatten().copied().collect();
            for (i, p) in plan.iter().enumerate() {
                let state = match cur {
                    Some(c) if i < c => {
                        if !reached.contains(&i) {
                            continue; // skipped step (e.g. nothing to shrink)
                        }
                        0
                    }
                    Some(c) if i == c => 1,
                    _ => 2,
                };
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    match state {
                        0 => {
                            ui.painter().circle_filled(r.center(), 9.0, SUCCESS_SOFT);
                            paint_icon(ui.painter(), r.shrink(4.0), Icon::Check, SUCCESS);
                        }
                        1 => {
                            let t = ui.input(|i| i.time) as f32;
                            let a = 0.55 + 0.45 * (t * 3.0).sin().abs();
                            ui.painter().circle_stroke(
                                r.center(),
                                8.0,
                                egui::Stroke::new(1.5, ACCENT.gamma_multiply(0.35)),
                            );
                            ui.painter()
                                .circle_filled(r.center(), 5.0, ACCENT.gamma_multiply(a));
                            ui.ctx().request_repaint_after(Duration::from_millis(50));
                        }
                        _ => {
                            ui.painter().circle_stroke(
                                r.center(),
                                8.0,
                                egui::Stroke::new(1.5, BORDER_STRONG),
                            );
                        }
                    }
                    let col = match state {
                        0 => MUTED,
                        1 => TEXT,
                        _ => FAINT,
                    };
                    let mut text = RichText::new(*p).color(col).size(13.5);
                    if state == 1 {
                        text = text.font(semibold(13.5));
                    }
                    ui.label(text);
                });
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if button(ui, "Cancel", Kind::Secondary, !cancelling).clicked() {
                    job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if link(
                        ui,
                        if self.show_log {
                            "Hide details"
                        } else {
                            "Show details"
                        },
                    )
                    .clicked()
                    {
                        self.show_log = !self.show_log;
                    }
                });
            });
            if self.show_log {
                ui.add_space(8.0);
                self.log_view(ui);
            }
        });
    }

    fn log_view(&mut self, ui: &mut Ui) {
        egui::Frame::new()
            .fill(Color32::from_rgb(0xF6, 0xF8, 0xFA))
            .stroke(egui::Stroke::new(1.0, BORDER))
            .corner_radius(egui::CornerRadius::same(R_CTRL))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for l in &self.log {
                            let c = if l.contains("ERROR") || l.contains("FAILED") {
                                DANGER
                            } else if l.contains("WARNING") {
                                WARN
                            } else {
                                MUTED
                            };
                            ui.label(RichText::new(l).monospace().color(c));
                        }
                    });
                ui.horizontal(|ui| {
                    if link(ui, "Copy log").clicked() {
                        ui.ctx().copy_text(self.log.join("\n"));
                    }
                });
            });
    }

    fn ui_done(&mut self, ui: &mut Ui) {
        let Some(o) = &self.outcome else {
            self.screen = Screen::Home;
            return;
        };
        let (ok, from, data, error) = (o.ok, o.from, o.data.clone(), o.error.clone());
        let mut go: Option<Screen> = None;
        ui.add_space(24.0);
        card(ui, |ui| {
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                if ok {
                    icon_badge(ui, Icon::Check, 64.0, SUCCESS, SUCCESS_SOFT);
                } else {
                    icon_badge(ui, Icon::Alert, 64.0, DANGER, DANGER_SOFT);
                }
                ui.add_space(8.0);
                let fail_title = format!("{} didn't finish", self.job_title);
                ui.label(
                    RichText::new(if ok {
                        data.title.as_str()
                    } else {
                        fail_title.as_str()
                    })
                    .font(semibold(22.0)),
                );
                ui.add_space(2.0);
                if ok {
                    ui.label(RichText::new(&data.message).color(MUTED));
                } else {
                    ui.label(RichText::new(friendly_error(&error)).color(TEXT));
                }
            });
            if !ok && error != "The operation was cancelled." {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(DANGER_SOFT)
                    .corner_radius(egui::CornerRadius::same(R_CTRL))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&error).color(DANGER).size(12.5));
                    });
            }
            if let Some((before, after)) = data.sizes {
                ui.add_space(14.0);
                let w = ui.available_width();
                for (label, v, col) in [
                    ("Before", before, Color32::from_rgb(0xC6, 0xCE, 0xD6)),
                    ("After", after, ACCENT),
                ] {
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [60.0, 20.0],
                            egui::Label::new(RichText::new(label).color(MUTED)),
                        );
                        let bw = (w - 170.0) * (v as f32 / before.max(1) as f32).clamp(0.01, 1.0);
                        let (r, _) = ui.allocate_exact_size(vec2(w - 170.0, 14.0), Sense::hover());
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(r.min, vec2(bw, 14.0)),
                            egui::CornerRadius::same(7),
                            col,
                        );
                        ui.label(RichText::new(size_str(v)).font(semibold(13.5)));
                    });
                }
                if after < before {
                    ui.add_space(4.0);
                    ui.vertical_centered(|ui| {
                        chip(
                            ui,
                            &format!(
                                "{:.0}% smaller",
                                100.0 - after as f64 * 100.0 / before as f64
                            ),
                            SUCCESS,
                            SUCCESS_SOFT,
                        );
                    });
                }
            }
            if let Some(p) = &data.path {
                ui.add_space(14.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(0xF6, 0xF8, 0xFA))
                    .corner_radius(egui::CornerRadius::same(R_CTRL))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                            paint_icon(ui.painter(), r, Icon::File, MUTED);
                            ui.add(
                                egui::Label::new(RichText::new(p.display().to_string()).size(13.0))
                                    .truncate(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if cfg!(windows) && link(ui, "Show in folder").clicked() {
                                        show_in_folder(p);
                                    }
                                },
                            );
                        });
                    });
            }
            if !data.hashes.is_empty() {
                ui.add_space(10.0);
                for (k, v) in &data.hashes {
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [150.0, 20.0],
                            egui::Label::new(RichText::new(k).color(MUTED).size(12.5)),
                        );
                        ui.label(RichText::new(v).monospace());
                        if icon_button(ui, Icon::Copy, "Copy").clicked() {
                            ui.ctx().copy_text(v.clone());
                        }
                    });
                }
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if !self.log.is_empty()
                    && link(
                        ui,
                        if self.show_log {
                            "Hide details"
                        } else {
                            "Show details"
                        },
                    )
                    .clicked()
                {
                    self.show_log = !self.show_log;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ok && from == Screen::Shrink {
                        if button(ui, "Write it to a disk", Kind::Primary, true).clicked() {
                            go = Some(Screen::Write);
                        }
                        if button(ui, "Shrink another", Kind::Secondary, true).clicked() {
                            go = Some(Screen::Shrink);
                        }
                    } else if ok {
                        if button_sized(ui, "Done", Kind::Primary, true, 110.0).clicked() {
                            go = Some(Screen::Home);
                        }
                    } else {
                        if button(ui, "Back", Kind::Primary, true).clicked() {
                            go = Some(from);
                        }
                        if button(ui, "Home", Kind::Secondary, true).clicked() {
                            go = Some(Screen::Home);
                        }
                    }
                });
            });
            if self.show_log {
                ui.add_space(8.0);
                self.log_view(ui);
            }
        });
        if let Some(s) = go {
            if ok && from == Screen::Shrink && s == Screen::Write {
                if let Some(p) = &data.path {
                    self.wr_image = Some(Picked::new(p.clone(), ui.ctx()));
                }
            }
            if s == Screen::Shrink && ok {
                self.sh_image = None;
            }
            self.outcome = None;
            self.screen = s;
        }
    }

    // ------------------------------------------------------------ dialogs
    fn ui_dialogs(&mut self, ctx: &egui::Context) {
        if let Some((image, disk)) = self.confirm.clone() {
            let mut decision = None;
            egui::Modal::new(egui::Id::unique("confirm")).frame(modal_frame()).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    icon_badge(ui, Icon::Alert, 40.0, DANGER, DANGER_SOFT);
                    ui.label(RichText::new(format!("Erase {}?", disk_title(&disk))).font(semibold(19.0)));
                });
                ui.add_space(8.0);
                let name = image.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                ui.label(format!("Everything on this disk will be permanently replaced by {name}."));
                ui.add_space(6.0);
                ui.label(RichText::new(disk_detail(&disk)).color(MUTED).size(13.0));
                if !disk.is_safe_target() {
                    ui.add_space(6.0);
                    notice(ui, Icon::Alert, "This is an internal drive, not a removable one. Make sure it's the right disk.", DANGER, DANGER_SOFT);
                }
                ui.add_space(14.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, "Erase and write", Kind::Danger, true).clicked() {
                        decision = Some(true);
                    }
                    if button(ui, "Cancel", Kind::Secondary, true).clicked() {
                        decision = Some(false);
                    }
                });
            });
            match decision {
                Some(true) => {
                    self.confirm = None;
                    self.do_write(image, disk);
                }
                Some(false) => self.confirm = None,
                None => {}
            }
        }
        if let Some(p) = self.drop_choice.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("dropchoice"))
                .frame(modal_frame())
                .show(ctx, |ui| {
                    ui.set_width(420.0);
                    let name = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    ui.label(RichText::new("What should diskman do with").color(MUTED));
                    ui.label(RichText::new(name).font(semibold(18.0)));
                    ui.add_space(10.0);
                    let w = ui.available_width();
                    for (scr, icon, t, d) in [
                        (
                            Screen::Shrink,
                            Icon::Shrink,
                            "Shrink it",
                            "Make the image as small as possible",
                        ),
                        (
                            Screen::Write,
                            Icon::Write,
                            "Write it to a disk",
                            "Flash it to an SD card or USB drive",
                        ),
                        (
                            Screen::Verify,
                            Icon::Verify,
                            "Verify / checksum it",
                            "Compare with a disk or calculate hashes",
                        ),
                    ] {
                        if action_row(ui, icon, t, d).clicked() {
                            let pk = Picked::new(p.clone(), ui.ctx());
                            match scr {
                                Screen::Shrink => self.sh_image = Some(pk),
                                Screen::Write => self.wr_image = Some(pk),
                                _ => self.vf_image = Some(pk),
                            }
                            self.screen = scr;
                            close = true;
                        }
                        ui.add_space(2.0);
                    }
                    let _ = w;
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Cancel", Kind::Secondary, true).clicked() {
                            close = true;
                        }
                    });
                });
            if close {
                self.drop_choice = None;
            }
        }
        if self.settings_open {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("settings")).frame(modal_frame()).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(RichText::new("Settings").font(semibold(19.0)));
                ui.add_space(8.0);
                toggle_row(ui, &mut self.check_updates, "Check for updates", "Looks for a newer release on GitHub at startup.");
                ui.horizontal(|ui| {
                    let st = self.upd.lock().unwrap().clone();
                    let (text, col) = match &st {
                        UpdState::Idle => ("".to_string(), MUTED),
                        UpdState::Checking => ("Checking…".to_string(), MUTED),
                        UpdState::UpToDate => (format!("You have the latest version ({}).", crate::update::current_version()), SUCCESS),
                        UpdState::Available(r) => (format!("diskman {} is available.", r.version()), ACCENT),
                        UpdState::Installed(v) => (format!("diskman {v} is installed; restart to use it."), SUCCESS),
                        UpdState::Failed(e) => (format!("Couldn't check: {e}"), WARN),
                    };
                    if link(ui, "Check now").clicked() {
                        self.check_for_update(ui.ctx());
                    }
                    if let UpdState::Available(r) = &st {
                        if !self.running() && link(ui, "Update now").clicked() {
                            self.start_update(r.clone());
                            close = true;
                        }
                    }
                    ui.add(egui::Label::new(RichText::new(text).color(col).size(12.5)).truncate());
                });
                ui.add_space(4.0);
                toggle_row(ui, &mut self.verbose, "Detailed log", "Show every step in the details view.");
                toggle_row(ui, &mut self.debug_log, "Save a debug log file when shrinking", "Writes diskman.log next to the result.");
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.label(RichText::new(format!("diskman {}", crate::update::current_version())).font(semibold(14.0)));
                ui.label(RichText::new("Free software under the GNU GPL v3. Shrinking is a native re-implementation of PiShrink.").color(MUTED).size(12.5));
                ui.hyperlink_to("github.com/effishen/diskman", "https://github.com/effishen/diskman");
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, "Close", Kind::Primary, true).clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.settings_open = false;
                self.save_settings();
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.pump();
        let ctx = ui.ctx().clone();
        let running = self.running();
        if running {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        // Keep the disk list fresh while a disk is being chosen.
        if !running && matches!(self.screen, Screen::Write | Screen::Backup | Screen::Verify) {
            let now = ctx.input(|i| i.time);
            if now - self.last_scan > 3.0 {
                self.last_scan = now;
                self.refresh_disks();
            }
            ctx.request_repaint_after(Duration::from_secs(3));
        }
        // Drag and drop
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if let Some(p) = dropped.into_iter().next() {
            if !running && self.confirm.is_none() {
                match self.screen {
                    Screen::Shrink => self.sh_image = Some(Picked::new(p, &ctx)),
                    Screen::Write => self.wr_image = Some(Picked::new(p, &ctx)),
                    Screen::Verify => self.vf_image = Some(Picked::new(p, &ctx)),
                    _ => self.drop_choice = Some(p),
                }
            }
        }

        egui::Panel::top("bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .stroke(egui::Stroke::new(1.0, BORDER)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let in_flow = matches!(
                        self.screen,
                        Screen::Shrink | Screen::Write | Screen::Backup | Screen::Verify
                    );
                    if in_flow {
                        if icon_button(ui, Icon::Back, "Back to start").clicked() {
                            self.screen = Screen::Home;
                        }
                    }
                    let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                    ui.painter()
                        .rect_filled(r, egui::CornerRadius::same(8), ACCENT);
                    paint_icon(ui.painter(), r.shrink(6.0), Icon::SdCard, Color32::WHITE);
                    let t = ui.add(
                        egui::Label::new(RichText::new("diskman").font(semibold(17.0)))
                            .sense(Sense::click()),
                    );
                    if (resp.clicked() || t.clicked()) && !running {
                        self.screen = Screen::Home;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Gear, "Settings and about").clicked() {
                            self.settings_open = true;
                        }
                    });
                });
            });

        if matches!(
            self.screen,
            Screen::Shrink | Screen::Write | Screen::Backup | Screen::Verify
        ) {
            egui::Panel::bottom("actions")
                .frame(
                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .inner_margin(egui::Margin::symmetric(24, 12))
                        .stroke(egui::Stroke::new(1.0, BORDER)),
                )
                .show(ui, |ui| self.ui_actions(ui));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let avail = ui.available_width();
                        let avail_h = ui.available_height();
                        let w = (avail - 48.0).min(780.0);
                        ui.add_space(22.0);
                        ui.horizontal(|ui| {
                            ui.add_space(((avail - w) / 2.0).max(0.0));
                            ui.vertical(|ui| {
                                ui.set_width(w);
                                match self.screen {
                                    Screen::Home => self.ui_home(ui, avail_h),
                                    Screen::Shrink => self.ui_shrink(ui, hovering),
                                    Screen::Write => self.ui_write(ui, hovering),
                                    Screen::Backup => self.ui_backup(ui),
                                    Screen::Verify => self.ui_verify(ui, hovering),
                                    Screen::Running => self.ui_running(ui),
                                    Screen::Done => self.ui_done(ui),
                                }
                            });
                        });
                    });
                // Drop overlay
                if hovering && !running && self.screen != Screen::Backup {
                    let r = ui.max_rect();
                    let p = ui.painter();
                    p.rect_filled(
                        r.shrink(10.0),
                        egui::CornerRadius::same(16),
                        ACCENT.gamma_multiply(0.10),
                    );
                    p.rect_stroke(
                        r.shrink(10.0),
                        egui::CornerRadius::same(16),
                        egui::Stroke::new(2.0, ACCENT),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop the image to open it",
                        semibold(22.0),
                        ACCENT,
                    );
                }
            });

        self.ui_dialogs(&ctx);
        self.ui_update_dialog(&ctx);
    }
}

/// A plain-language explanation for common failures.
fn friendly_error(e: &str) -> String {
    let l = e.to_lowercase();
    if l.contains("cancelled") {
        "You cancelled it. If a disk was being written, it now holds an incomplete image.".into()
    } else if l.contains("physicaldrive")
        && (l.contains("cannot open") || l.contains("access is denied"))
    {
        "Windows didn't let diskman open the disk. Check that it's still plugged in, close programs using it, and make sure diskman runs as administrator.".into()
    } else if l.contains("in use and cannot be locked") {
        "A program is still using the disk. Close any Explorer windows or apps showing it and try again.".into()
    } else if l.contains("not ext2/3/4") || l.contains("unable to shrink this type") {
        "The last partition of this image isn't a Linux (ext2/3/4) filesystem, so it can't be shrunk.".into()
    } else if l.contains("larger than the disk") {
        "The image doesn't fit on this disk. Use a bigger card or a shrunk image.".into()
    } else if l.contains("verify failed") {
        "The disk doesn't match the image. The card may be faulty or counterfeit — try another one."
            .into()
    } else if l.contains("no space") || l.contains("os error 112") || l.contains("os error 28") {
        "There isn't enough free space where you're saving the result.".into()
    } else if l.contains("filesystem error") || l.contains("corrupt") {
        "The filesystem in the image is damaged. Try again with \"Try harder to repair\" turned on in the advanced options.".into()
    } else {
        "Here's what went wrong:".into()
    }
}

fn modal_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::WHITE)
        .stroke(egui::Stroke::new(1.0, BORDER))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(24))
        .shadow(egui::Shadow {
            offset: [0, 12],
            blur: 40,
            spread: 0,
            color: Color32::from_black_alpha(50),
        })
}

fn icon() -> egui::IconData {
    let rgba = include_bytes!("../../assets/icon64.rgba").to_vec();
    egui::IconData {
        rgba,
        width: 64,
        height: 64,
    }
}

pub fn run(initial: Option<PathBuf>) -> anyhow::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("diskman")
        .with_inner_size([960.0, 760.0])
        .with_min_inner_size([760.0, 580.0])
        .with_drag_and_drop(true)
        .with_icon(icon());
    let mk = |renderer| eframe::NativeOptions {
        viewport: viewport.clone(),
        renderer,
        centered: true,
        ..Default::default()
    };
    let creator = |init: Option<PathBuf>| -> eframe::AppCreator<'static> {
        Box::new(move |cc| Ok(Box::new(App::new(cc, init))))
    };
    let first = if std::env::var_os("DISKMAN_GL").is_some() {
        eframe::Renderer::Glow
    } else {
        eframe::Renderer::Wgpu
    };
    let second = if first == eframe::Renderer::Wgpu {
        eframe::Renderer::Glow
    } else {
        eframe::Renderer::Wgpu
    };
    match eframe::run_native("diskman", mk(first), creator(initial.clone())) {
        Ok(()) => Ok(()),
        Err(e1) => eframe::run_native("diskman", mk(second), creator(initial))
            .map_err(|e2| anyhow::anyhow!("could not open a window: {e1}; {e2}")),
    }
}
