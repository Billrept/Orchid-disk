use std::{env, process::ExitCode, sync::Arc};

use orbit_core::FileSystemReader;
use orbit_desktop::{
    model::Model,
    ui::{App, NativeFolderPicker},
};

const USAGE: &str = "Usage: orbit-desktop [--trace | --help]\n\
                     Opens the Folder Orbit preview window. It never scans on launch.\n\
                     --trace  print one path-free line per state change to stderr";

fn main() -> ExitCode {
    let mut trace = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--trace" => trace = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = trace;
        eprintln!("The Folder Orbit preview window is Mac-only for now.");
        ExitCode::from(1)
    }

    #[cfg(target_os = "macos")]
    {
        let mut model = Model::new(
            Box::new(orbit_desktop::macos::MacVolumes),
            Arc::new(FileSystemReader::new()),
        );
        model.set_trace(trace);
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("Folder Orbit (preview)")
                .with_inner_size([720.0, 480.0]),
            ..Default::default()
        };
        let outcome = eframe::run_native(
            "Folder Orbit",
            options,
            Box::new(move |_cc| Ok(Box::new(App::new(model, Box::new(NativeFolderPicker))))),
        );
        match outcome {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Folder Orbit could not open its window: {error}");
                ExitCode::from(1)
            }
        }
    }
}
