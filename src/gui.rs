// SPDX-License-Identifier: GPL-3.0-or-later
//! The diskman window.

use crate::compress::Compression;
use crate::disk::{DiskInfo, list_disks};
use crate::ext4::Reporter;
use crate::imager::{self, HashKind, ReadOptions, WriteOptions};
use crate::pishrink::{self, ShrinkOptions};
use crate::report::{Job, JobReporter, human};
use eframe::egui::{self, Color32, RichText};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Shrink,
    Write,
    Read,
    Verify,
    About,
}

struct ShrinkForm {
    input: String,
    output: String,
    autoexpand: bool,
    repair: bool,
    compression: Compression,
    parallel: bool,
    verbose: bool,
    debug_log: bool,
}

struct WriteForm {
    image: String,
    image_info: String,
    disk: Option<usize>,
    verify: bool,
    md5: bool,
    sha1: bool,
    sha256: bool,
    eject: bool,
}

struct ReadForm {
    disk: Option<usize>,
    output: String,
    allocated_only: bool,
    compression: Compression,
    shrink_after: bool,
    verify: bool,
    md5: bool,
    sha1: bool,
    sha256: bool,
}

struct VerifyForm {
    image: String,
    disk: Option<usize>,
    md5: bool,
    sha1: bool,
    sha256: bool,
}

enum Pending {
    Write { image: PathBuf, disk: DiskInfo },
}

pub struct DiskmanApp {
    tab: Tab,
    shrink: ShrinkForm,
    write: WriteForm,
    read: ReadForm,
    verify: VerifyForm,
    disks: Vec<DiskInfo>,
    show_all_disks: bool,
    disk_error: Option<String>,
    job: Option<Arc<Job>>,
    job_title: String,
    log: Vec<String>,
    log_seen: usize,
    pending: Option<Pending>,
    result: Option<(bool, String)>,
    check_updates: bool,
    update_msg: Arc<Mutex<Option<String>>>,
    admin: bool,
}

fn hashes(md5: bool, sha1: bool, sha256: bool) -> Vec<HashKind> {
    let mut v = Vec::new();
    if md5 {
        v.push(HashKind::Md5);
    }
    if sha1 {
        v.push(HashKind::Sha1);
    }
    if sha256 {
        v.push(HashKind::Sha256);
    }
    v
}

fn default_output(input: &Path, suffix: &str) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".into());
    let stem = stem.trim_end_matches(".img").to_string();
    input.with_file_name(format!("{stem}{suffix}.img"))
}

const IMAGE_EXTS: &[&str] = &[
    "img", "bin", "raw", "iso", "dd", "gz", "xz", "zst", "zip", "vhd", "vhdx", "vdi", "vmdk",
    "e01", "E01",
];

impl DiskmanApp {
    pub fn new() -> Self {
        let mut app = DiskmanApp {
            tab: Tab::Shrink,
            shrink: ShrinkForm {
                input: String::new(),
                output: String::new(),
                autoexpand: true,
                repair: false,
                compression: Compression::None,
                parallel: true,
                verbose: false,
                debug_log: false,
            },
            write: WriteForm {
                image: String::new(),
                image_info: String::new(),
                disk: None,
                verify: true,
                md5: false,
                sha1: false,
                sha256: false,
                eject: false,
            },
            read: ReadForm {
                disk: None,
                output: String::new(),
                allocated_only: true,
                compression: Compression::None,
                shrink_after: false,
                verify: false,
                md5: false,
                sha1: false,
                sha256: false,
            },
            verify: VerifyForm {
                image: String::new(),
                disk: None,
                md5: true,
                sha1: false,
                sha256: true,
            },
            disks: Vec::new(),
            show_all_disks: false,
            disk_error: None,
            job: None,
            job_title: String::new(),
            log: vec![format!("diskman {} ready.", env!("CARGO_PKG_VERSION"))],
            log_seen: 0,
            pending: None,
            result: None,
            check_updates: true,
            update_msg: Arc::new(Mutex::new(None)),
            admin: crate::disk::is_admin(),
        };
        app.refresh_disks();
        let msg = app.update_msg.clone();
        std::thread::spawn(move || {
            if let Some(m) = crate::update::check_message() {
                *msg.lock().unwrap() = Some(m);
            }
        });
        app
    }

    fn refresh_disks(&mut self) {
        match list_disks() {
            Ok(d) => {
                self.disks = d;
                self.disk_error = None;
            }
            Err(e) => self.disk_error = Some(format!("{e:#}")),
        }
        for sel in [
            &mut self.write.disk,
            &mut self.read.disk,
            &mut self.verify.disk,
        ] {
            if sel.is_some_and(|i| i >= self.disks.len()) {
                *sel = None;
            }
        }
    }

    fn running(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|j| j.state.lock().unwrap().finished.is_none())
    }

    fn start<F>(&mut self, title: &str, verbose: bool, logfile: Option<PathBuf>, f: F)
    where
        F: FnOnce(&JobReporter) -> anyhow::Result<String> + Send + 'static,
    {
        let job = Job::new();
        self.job = Some(job.clone());
        self.job_title = title.to_string();
        self.log.push(String::new());
        self.log.push(format!("=== {title} ==="));
        self.log_seen = 0;
        let mut rep = JobReporter::new(job.clone());
        rep.verbose = verbose;
        if let Some(p) = logfile {
            if let Ok(f) = std::fs::File::create(&p) {
                rep.logfile = Some(Mutex::new(f));
                rep.info(&format!("Writing debug log to {}", p.display()));
            }
        }
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&rep)));
            let r = match r {
                Ok(Ok(msg)) => Ok(format!("{msg}\n(took {})", fmt_dur(started.elapsed()))),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(_) => Err("internal error (panic) - please report this".into()),
            };
            if let Err(e) = &r {
                rep.info(&format!("ERROR: {e}"));
            }
            job.state.lock().unwrap().finished = Some(r);
        });
    }

    fn pump_job(&mut self) {
        let Some(job) = &self.job else { return };
        let mut st = job.state.lock().unwrap();
        if st.lines.len() > self.log_seen {
            self.log.extend(st.lines[self.log_seen..].iter().cloned());
            self.log_seen = st.lines.len();
        }
        if let Some(r) = st.finished.take() {
            self.result = Some(match r {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            });
            drop(st);
            self.job = None;
            self.refresh_disks();
        }
    }

    // ------------------------------------------------------------- actions
    fn start_shrink(&mut self) {
        let f = &self.shrink;
        if f.input.trim().is_empty() {
            self.result = Some((false, "Choose an image file first.".into()));
            return;
        }
        let input = PathBuf::from(f.input.trim());
        let output = if f.output.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(f.output.trim()))
        };
        let opts = ShrinkOptions {
            input: input.clone(),
            output: output.clone(),
            autoexpand: f.autoexpand,
            repair: f.repair,
            compression: f.compression,
            parallel: f.parallel,
            level: None,
            verbose: f.verbose,
            debug_log: f.debug_log,
            overwrite: true,
        };
        let logfile = f.debug_log.then(|| {
            output
                .as_ref()
                .unwrap_or(&input)
                .with_file_name("diskman.log")
        });
        self.start("Shrink image", f.verbose, logfile, move |rep| {
            let r = pishrink::run(&opts, rep)?;
            Ok(format!(
                "Shrunk image saved to\n{}\n\n{} -> {}",
                r.path.display(),
                human(r.before),
                human(r.after)
            ))
        });
    }

    fn pick_and_shrink(&mut self) {
        let Some(p) = rfd::FileDialog::new()
            .set_title("Choose the image to shrink")
            .add_filter("Disk images", &["img", "bin", "raw", "dd", "iso"])
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        self.shrink.input = p.display().to_string();
        let def = default_output(&p, "_shrunk");
        let Some(o) = rfd::FileDialog::new()
            .set_title("Save the shrunk image as")
            .set_directory(p.parent().unwrap_or(Path::new(".")))
            .set_file_name(def.file_name().unwrap().to_string_lossy())
            .add_filter("Disk image", &["img"])
            .save_file()
        else {
            return;
        };
        self.shrink.output = o.display().to_string();
        self.start_shrink();
    }

    fn start_write(&mut self, image: PathBuf, disk: DiskInfo) {
        let opts = WriteOptions {
            verify: self.write.verify,
            hashes: hashes(self.write.md5, self.write.sha1, self.write.sha256),
            eject: self.write.eject,
        };
        self.start("Write image to disk", false, None, move |rep| {
            imager::write_image(&image, &disk, &opts, rep)?;
            Ok(format!(
                "{} was written to {}{}",
                image
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                disk.label(),
                if opts.verify {
                    "\nand verified successfully."
                } else {
                    "."
                }
            ))
        });
    }

    fn start_read(&mut self) {
        let Some(disk) = self.read.disk.and_then(|i| self.disks.get(i)).cloned() else {
            self.result = Some((false, "Choose a disk to read from.".into()));
            return;
        };
        if self.read.output.trim().is_empty() {
            self.result = Some((false, "Choose where to save the image.".into()));
            return;
        }
        let shrink = self.read.shrink_after;
        let mut out = PathBuf::from(self.read.output.trim());
        let ext = self.read.compression.ext();
        if !shrink && !ext.is_empty() && out.extension().and_then(|e| e.to_str()) != Some(ext) {
            out = PathBuf::from(format!("{}.{ext}", out.display()));
        }
        let ropts = ReadOptions {
            allocated_only: self.read.allocated_only || shrink,
            compression: if shrink {
                Compression::None
            } else {
                self.read.compression
            },
            hashes: hashes(self.read.md5, self.read.sha1, self.read.sha256),
            verify: self.read.verify,
        };
        let sopts = ShrinkOptions {
            input: PathBuf::new(),
            output: Some(out.clone()),
            autoexpand: self.shrink.autoexpand,
            repair: self.shrink.repair,
            compression: self.read.compression,
            parallel: self.shrink.parallel,
            level: None,
            verbose: self.shrink.verbose,
            debug_log: false,
            overwrite: true,
        };
        self.start("Read disk to image", false, None, move |rep| {
            if shrink {
                let tmp = out.with_extension("diskman-tmp.img");
                imager::read_disk(&disk, &tmp, &ropts, rep)?;
                rep.stage("Shrinking the image (PiShrink)");
                let mut so = sopts;
                so.input = tmp.clone();
                let r = pishrink::run(&so, rep);
                let _ = std::fs::remove_file(&tmp);
                let r = r?;
                Ok(format!(
                    "Saved and shrunk to\n{}\n({})",
                    r.path.display(),
                    human(r.after)
                ))
            } else {
                imager::read_disk(&disk, &out, &ropts, rep)?;
                Ok(format!("{} saved to\n{}", disk.label(), out.display()))
            }
        });
    }

    // ------------------------------------------------------------------ UI
    fn disk_combo(
        ui: &mut egui::Ui,
        id: &str,
        disks: &[DiskInfo],
        show_all: bool,
        sel: &mut Option<usize>,
    ) {
        let label = sel
            .and_then(|i| disks.get(i))
            .map(|d| d.label())
            .unwrap_or_else(|| "Select a disk…".into());
        egui::ComboBox::from_id_salt(id).width(ui.available_width() - 90.0).selected_text(label).show_ui(ui, |ui| {
            let mut any = false;
            for (i, d) in disks.iter().enumerate() {
                if !show_all && !d.is_safe_target() {
                    continue;
                }
                any = true;
                let mut text = RichText::new(d.label());
                if d.system {
                    text = text.color(Color32::from_rgb(200, 60, 60));
                }
                ui.selectable_value(sel, Some(i), text);
            }
            if !any {
                ui.label("No removable disks found. Insert an SD card / USB stick and press Refresh.");
            }
        });
    }

    fn file_row(
        ui: &mut egui::Ui,
        label: &str,
        value: &mut String,
        save: bool,
        title: &str,
        exts: &[&str],
    ) -> bool {
        let mut picked = false;
        ui.horizontal(|ui| {
            ui.label(label);
            let w = ui.available_width() - 90.0;
            ui.add(egui::TextEdit::singleline(value).desired_width(w));
            if ui.button("Browse…").clicked() {
                let start = PathBuf::from(value.trim());
                let mut d = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = start.parent().filter(|p| p.is_dir()) {
                    d = d.set_directory(dir);
                }
                if !exts.is_empty() {
                    d = d.add_filter("Images", exts);
                }
                d = d.add_filter("All files", &["*"]);
                let r = if save {
                    if let Some(n) = start.file_name() {
                        d = d.set_file_name(n.to_string_lossy());
                    }
                    d.save_file()
                } else {
                    d.pick_file()
                };
                if let Some(p) = r {
                    *value = p.display().to_string();
                    picked = true;
                }
            }
        });
        picked
    }

    fn hash_row(ui: &mut egui::Ui, md5: &mut bool, sha1: &mut bool, sha256: &mut bool) {
        ui.horizontal(|ui| {
            ui.label("Checksums:");
            ui.checkbox(md5, "MD5");
            ui.checkbox(sha1, "SHA-1");
            ui.checkbox(sha256, "SHA-256");
        });
    }

    fn compression_row(ui: &mut egui::Ui, c: &mut Compression) {
        ui.horizontal(|ui| {
            ui.label("Compression:");
            ui.radio_value(c, Compression::None, "None");
            ui.radio_value(c, Compression::Gzip, "gzip (.gz)");
            ui.radio_value(c, Compression::Xz, "xz (.xz)");
        });
    }

    fn ui_shrink(&mut self, ui: &mut egui::Ui) {
        ui.heading("Shrink a Raspberry Pi / Linux image");
        ui.label("Like PiShrink: the image is shrunk to the smallest size that still holds its data, and (optionally) grows back to fill the card on first boot. The original file is not changed.");
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            let b = egui::Button::new(RichText::new("Choose an image and shrink it…").size(18.0))
                .min_size(egui::vec2(340.0, 44.0));
            if ui.add(b).clicked() {
                self.pick_and_shrink();
            }
        });
        ui.add_space(10.0);
        ui.separator();
        ui.label(RichText::new("Or set the files yourself:").strong());
        let f = &mut self.shrink;
        if Self::file_row(
            ui,
            "Image:     ",
            &mut f.input,
            false,
            "Choose the image to shrink",
            &["img", "bin", "raw", "dd", "iso"],
        ) && f.output.is_empty()
        {
            f.output = default_output(Path::new(&f.input), "_shrunk")
                .display()
                .to_string();
        }
        Self::file_row(
            ui,
            "Save as:  ",
            &mut f.output,
            true,
            "Save the shrunk image as",
            &["img"],
        );
        ui.small("Leave \"Save as\" empty to shrink the image file in place.");
        ui.add_space(6.0);
        egui::CollapsingHeader::new("Options")
            .default_open(true)
            .show(ui, |ui| {
                ui.checkbox(
                    &mut f.autoexpand,
                    "Expand the filesystem to fill the card on first boot",
                )
                .on_hover_text("Unchecked = PiShrink -s");
                ui.checkbox(
                    &mut f.repair,
                    "Use advanced filesystem repair if the normal check fails (-r)",
                );
                Self::compression_row(ui, &mut f.compression);
                ui.checkbox(&mut f.parallel, "Compress using all CPU cores (-a)");
                ui.checkbox(&mut f.verbose, "Verbose log (-v)");
                ui.checkbox(
                    &mut f.debug_log,
                    "Write a debug log file next to the output (-d)",
                );
                ui.checkbox(
                    &mut self.check_updates,
                    "Check for updates at startup (unchecked = -n)",
                );
            });
        ui.add_space(8.0);
        if ui
            .add(
                egui::Button::new(RichText::new("Shrink").size(16.0))
                    .min_size(egui::vec2(120.0, 32.0)),
            )
            .clicked()
        {
            self.start_shrink();
        }
    }

    fn ui_write(&mut self, ui: &mut egui::Ui) {
        ui.heading("Write an image to a disk");
        ui.label("Raw .img/.iso, compressed .img.gz/.xz/.zst/.zip, and virtual disks: VHD, VHDX, VDI, VMDK, E01.");
        ui.add_space(6.0);
        let f = &mut self.write;
        if Self::file_row(
            ui,
            "Image:",
            &mut f.image,
            false,
            "Choose an image to write",
            IMAGE_EXTS,
        ) {
            f.image_info.clear();
        }
        if f.image_info.is_empty() && !f.image.trim().is_empty() {
            let p = PathBuf::from(f.image.trim());
            f.image_info = match crate::imgfmt::open_image(&p) {
                Ok(i) => format!(
                    "{}{}",
                    i.format,
                    i.size
                        .map(|s| format!(", {} ({} bytes)", human(s), s))
                        .unwrap_or_else(|| ", size known after decompressing".into())
                ),
                Err(e) => format!("Cannot read this image: {e:#}"),
            };
        }
        if !f.image_info.is_empty() {
            ui.small(&f.image_info);
        }
        ui.horizontal(|ui| {
            ui.label("Disk:  ");
            Self::disk_combo(
                ui,
                "write_disk",
                &self.disks,
                self.show_all_disks,
                &mut f.disk,
            );
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut f.verify, "Verify after writing");
            ui.checkbox(&mut f.eject, "Eject when done");
        });
        Self::hash_row(ui, &mut f.md5, &mut f.sha1, &mut f.sha256);
        ui.add_space(8.0);
        if ui
            .add(
                egui::Button::new(RichText::new("Write").size(16.0))
                    .min_size(egui::vec2(120.0, 32.0)),
            )
            .clicked()
        {
            let disk = f.disk.and_then(|i| self.disks.get(i)).cloned();
            match (f.image.trim().is_empty(), disk) {
                (true, _) => self.result = Some((false, "Choose an image file first.".into())),
                (_, None) => self.result = Some((false, "Choose the disk to write to.".into())),
                (false, Some(d)) => {
                    self.pending = Some(Pending::Write {
                        image: PathBuf::from(f.image.trim()),
                        disk: d,
                    })
                }
            }
        }
    }

    fn ui_read(&mut self, ui: &mut egui::Ui) {
        ui.heading("Read a disk into an image file");
        ui.add_space(6.0);
        let f = &mut self.read;
        ui.horizontal(|ui| {
            ui.label("Disk:     ");
            Self::disk_combo(
                ui,
                "read_disk",
                &self.disks,
                self.show_all_disks,
                &mut f.disk,
            );
        });
        Self::file_row(
            ui,
            "Save as: ",
            &mut f.output,
            true,
            "Save the disk image as",
            &["img"],
        );
        ui.checkbox(
            &mut f.allocated_only,
            "Read only allocated partitions (skip empty space after the last partition)",
        );
        Self::compression_row(ui, &mut f.compression);
        ui.checkbox(
            &mut f.shrink_after,
            "Shrink the image afterwards (PiShrink, uses the options on the Shrink tab)",
        );
        ui.add_enabled(
            f.compression == Compression::None && !f.shrink_after,
            egui::Checkbox::new(
                &mut f.verify,
                "Verify the image against the disk after reading",
            ),
        );
        Self::hash_row(ui, &mut f.md5, &mut f.sha1, &mut f.sha256);
        ui.add_space(8.0);
        if ui
            .add(
                egui::Button::new(RichText::new("Read").size(16.0))
                    .min_size(egui::vec2(120.0, 32.0)),
            )
            .clicked()
        {
            self.start_read();
        }
    }

    fn ui_verify(&mut self, ui: &mut egui::Ui) {
        ui.heading("Verify and checksum");
        ui.add_space(6.0);
        let f = &mut self.verify;
        Self::file_row(
            ui,
            "Image:",
            &mut f.image,
            false,
            "Choose an image",
            IMAGE_EXTS,
        );
        ui.horizontal(|ui| {
            ui.label("Disk:  ");
            Self::disk_combo(ui, "verify_disk", &self.disks, true, &mut f.disk);
        });
        Self::hash_row(ui, &mut f.md5, &mut f.sha1, &mut f.sha256);
        ui.add_space(8.0);
        let image = PathBuf::from(f.image.trim());
        let disk = f.disk.and_then(|i| self.disks.get(i)).cloned();
        let kinds = hashes(f.md5, f.sha1, f.sha256);
        let mut action: Option<u8> = None;
        ui.horizontal(|ui| {
            if ui.button("Verify image against disk").clicked() {
                action = Some(0);
            }
            if ui.button("Checksum image").clicked() {
                action = Some(1);
            }
            if ui.button("Checksum disk").clicked() {
                action = Some(2);
            }
        });
        match action {
            Some(0) => match disk {
                Some(d) if image.is_file() => self.start("Verify", false, None, move |rep| {
                    imager::verify_disk(&image, &d, rep)?;
                    Ok("The disk matches the image.".into())
                }),
                _ => self.result = Some((false, "Choose both an image and a disk.".into())),
            },
            Some(1) if image.is_file() => self.start("Checksum image", false, None, move |rep| {
                let r = imager::hash_image(&image, &kinds, rep)?;
                for (k, v) in &r {
                    rep.info(&format!("{k}: {v}"));
                }
                Ok(r.iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }),
            Some(2) => match disk {
                Some(d) => self.start("Checksum disk", false, None, move |rep| {
                    let r = imager::hash_disk(&d, &kinds, rep)?;
                    for (k, v) in &r {
                        rep.info(&format!("{k}: {v}"));
                    }
                    Ok(r.iter()
                        .map(|(k, v)| format!("{k}: {v}"))
                        .collect::<Vec<_>>()
                        .join("\n"))
                }),
                None => self.result = Some((false, "Choose a disk.".into())),
            },
            Some(_) => self.result = Some((false, "Choose an image file.".into())),
            None => {}
        }
    }

    fn ui_about(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("diskman {}", env!("CARGO_PKG_VERSION")));
        ui.label("Disk imaging and Raspberry Pi image shrinking for Windows, written in Rust.");
        ui.add_space(6.0);
        ui.label("• Shrink: a native re-implementation of PiShrink (no WSL, no e2fsprogs).");
        ui.label("• Write: raw, gz, xz, zst, zip, VHD, VHDX, VDI, VMDK and E01 images to SD cards and USB drives.");
        ui.label("• Read: save a disk as an image, optionally only the allocated partitions, compressed or shrunk.");
        ui.label("• Verify and checksum (MD5, SHA-1, SHA-256).");
        ui.add_space(6.0);
        ui.hyperlink_to(
            "github.com/effishen/diskman",
            "https://github.com/effishen/diskman",
        );
        ui.label("Licensed under the GNU General Public License v3.0 or later.");
        ui.label("PiShrink's rc.local first-boot expansion script is from PiShrink (MIT licence) by Drew Bonasera - see THIRD_PARTY_NOTICES.md.");
    }

    fn ui_progress_and_log(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        if let Some(job) = &self.job {
            let st = job.state.lock().unwrap();
            let frac = if st.total > 0 {
                (st.done as f64 / st.total as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let mut text = st.stage.clone();
            if st.total > 0 {
                text += &format!("  {:.1}%", frac * 100.0);
                if let Some(t) = st.stage_started {
                    let secs = t.elapsed().as_secs_f64();
                    if secs > 2.0 && frac > 0.01 {
                        let eta = secs / frac as f64 - secs;
                        text += &format!("  ~{} left", fmt_dur(Duration::from_secs_f64(eta)));
                    }
                }
            }
            drop(st);
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(text)
                        .desired_width(ui.available_width() - 90.0)
                        .animate(running),
                );
                if ui.button("Cancel").clicked() {
                    job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
        } else {
            ui.label(RichText::new("Ready.").weak());
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong());
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(self.log.join("\n"));
            }
            if ui.small_button("Clear").clicked() {
                self.log.clear();
            }
        });
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for l in &self.log {
                    let mut t = RichText::new(l).monospace();
                    if l.contains("ERROR") || l.contains("FAILED") {
                        t = t.color(Color32::from_rgb(220, 70, 70));
                    } else if l.starts_with("WARNING") || l.contains("WARNING") {
                        t = t.color(Color32::from_rgb(220, 160, 40));
                    }
                    ui.label(t);
                }
            });
    }
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}s", s)
    }
}

impl eframe::App for DiskmanApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump_job();
        let running = self.running();
        if running {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        let ctx = ui.ctx().clone();

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("diskman").size(20.0).strong());
                ui.add_space(12.0);
                ui.add_enabled_ui(!running, |ui| {
                    for (t, name) in [
                        (Tab::Shrink, "Shrink image"),
                        (Tab::Write, "Write to disk"),
                        (Tab::Read, "Read from disk"),
                        (Tab::Verify, "Verify / checksum"),
                        (Tab::About, "About"),
                    ] {
                        ui.selectable_value(&mut self.tab, t, RichText::new(name).size(15.0));
                    }
                });
            });
            if let Some(m) = self.update_msg.lock().unwrap().clone() {
                if self.check_updates {
                    ui.colored_label(Color32::from_rgb(40, 140, 220), m);
                }
            }
            if !self.admin && matches!(self.tab, Tab::Write | Tab::Read | Tab::Verify) {
                ui.colored_label(
                    Color32::from_rgb(220, 160, 40),
                    "Run diskman as administrator to access disks.",
                );
            }
            if let Some(e) = &self.disk_error {
                ui.colored_label(Color32::from_rgb(220, 70, 70), e);
            }
            if matches!(self.tab, Tab::Write | Tab::Read | Tab::Verify) {
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.show_all_disks,
                            "Show all disks (including internal drives)",
                        )
                        .changed()
                        && !self.show_all_disks
                    {
                        for sel in [&mut self.write.disk, &mut self.read.disk] {
                            if sel
                                .and_then(|i| self.disks.get(i))
                                .is_some_and(|d| !d.is_safe_target())
                            {
                                *sel = None;
                            }
                        }
                    }
                    if ui.button("Refresh disks").clicked() {
                        self.refresh_disks();
                    }
                });
            }
            ui.add_space(2.0);
        });

        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(170.0)
            .min_size(110.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                self.ui_progress_and_log(ui);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_enabled_ui(!running, |ui| match self.tab {
                    Tab::Shrink => self.ui_shrink(ui),
                    Tab::Write => self.ui_write(ui),
                    Tab::Read => self.ui_read(ui),
                    Tab::Verify => self.ui_verify(ui),
                    Tab::About => self.ui_about(ui),
                });
            });
        });

        // Confirmation before destroying a disk.
        if let Some(Pending::Write { image, disk }) = &self.pending {
            let (image, disk) = (image.clone(), disk.clone());
            let mut decision: Option<bool> = None;
            egui::Modal::new(egui::Id::unique("confirm")).show(&ctx, |ui| {
                ui.set_width(460.0);
                ui.heading("Overwrite this disk?");
                ui.add_space(6.0);
                ui.label(format!(
                    "Everything on\n\n    {}\n\nwill be destroyed and replaced with\n\n    {}",
                    disk.label(),
                    image.display()
                ));
                if !disk.volumes.is_empty() {
                    ui.label(format!(
                        "Volumes that will be unmounted: {}",
                        disk.volumes.join(", ")
                    ));
                }
                if !disk.is_safe_target() {
                    ui.colored_label(
                        Color32::from_rgb(220, 70, 70),
                        "This is NOT a removable disk. Double-check that it is the right one!",
                    );
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(
                            RichText::new("Yes, write it").color(Color32::from_rgb(220, 70, 70)),
                        )
                        .clicked()
                    {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
            match decision {
                Some(true) => {
                    self.pending = None;
                    self.start_write(image, disk);
                }
                Some(false) => self.pending = None,
                None => {}
            }
        }

        if let Some((ok, msg)) = self.result.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("result")).show(&ctx, |ui| {
                ui.set_width(440.0);
                ui.heading(if ok { "Done" } else { "Something went wrong" });
                ui.add_space(6.0);
                ui.label(&msg);
                ui.add_space(10.0);
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
            if close {
                self.result = None;
            }
        }
    }
}

fn icon() -> egui::IconData {
    let rgba = include_bytes!("../assets/icon64.rgba").to_vec();
    egui::IconData {
        rgba,
        width: 64,
        height: 64,
    }
}

pub fn run() -> anyhow::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title(format!("diskman {}", env!("CARGO_PKG_VERSION")))
        .with_inner_size([860.0, 780.0])
        .with_min_inner_size([640.0, 520.0])
        .with_icon(icon());
    let mk = |renderer| eframe::NativeOptions {
        viewport: viewport.clone(),
        renderer,
        centered: true,
        ..Default::default()
    };
    let creator =
        || -> eframe::AppCreator<'static> { Box::new(|_cc| Ok(Box::new(DiskmanApp::new()))) };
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
    match eframe::run_native("diskman", mk(first), creator()) {
        Ok(()) => Ok(()),
        Err(e1) => eframe::run_native("diskman", mk(second), creator())
            .map_err(|e2| anyhow::anyhow!("could not open a window: {e1}; {e2}")),
    }
}
