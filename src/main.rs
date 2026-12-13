// SPDX-License-Identifier: GPL-3.0-or-later
// diskman - disk imaging and Raspberry Pi image shrinking for Windows.
// Copyright (C) 2026 effishen
//
// This program is free software: you can redistribute it and/or modify it
// under the terms of the GNU General Public License as published by the Free
// Software Foundation, either version 3 of the License, or (at your option)
// any later version. See LICENSE.

// No console window when double-clicked; the CLI re-attaches to the parent console.
#![cfg_attr(windows, windows_subsystem = "windows")]

pub mod analyze;
pub mod cli;
pub mod compress;
pub mod disk;
pub mod ext4;
#[cfg(windows)]
pub mod gui;
pub mod imagecli;
pub mod imager;
pub mod imgfmt;
pub mod overlay;
pub mod part;
pub mod pishrink;
pub mod report;
pub mod update;

#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    {
        // No arguments, or a single image file ("Open with diskman" / dropped on the exe): open the window.
        let open_file = (args.len() == 2 && std::path::Path::new(&args[1]).is_file())
            .then(|| std::path::PathBuf::from(&args[1]));
        update::cleanup_old();
        if args.len() <= 1 || open_file.is_some() {
            if let Err(e) = gui::run(open_file) {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    MB_ICONERROR, MB_OK, MessageBoxW,
                };
                let w = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
                let msg = w(&format!("{e:#}"));
                let title = w("diskman");
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        msg.as_ptr(),
                        title.as_ptr(),
                        MB_OK | MB_ICONERROR,
                    )
                };
            }
            return;
        }
        attach_console();
        println!();
    }
    match cli::main(args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("diskman: {e:#}");
            std::process::exit(1);
        }
    }
}
