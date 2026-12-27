// No console window next to the app. Debug builds keep it, for `--probe` and the like.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod bode;
mod clock;
mod config;
mod device;
mod display;
mod export;
mod generator;
mod harmonics;
mod history;
mod mask;
mod math;
mod measure;
mod pace;
mod protocol;
mod record;
mod reference;
mod replay;
mod shortcuts;
mod signal;
mod simulator;
mod slow;
mod spectrum;
mod statistics;
mod support;
mod traces;
mod trend;
mod trigger;
mod uart;
mod units;

fn main() -> eframe::Result {
    let test: Option<fn() -> Result<(), String>> = match std::env::args().nth(1).as_deref() {
        Some("--probe") => Some(device::probe),
        Some("--write-test") => Some(device::write_test),
        Some("--measure") => Some(device::measure),
        Some("--zero") => Some(device::measure_zero),
        Some("--signal") => Some(signal::test),
        _ => None,
    };
    if let Some(test) = test {
        if let Err(e) = test() {
            eprintln!("Failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Okiedocus Fosc21C1 Oscilloscope")
            .with_inner_size([1200.0, 700.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        // Also the folder with the remembered settings, so not the full name.
        "Fosc21C1",
        native_options,
        Box::new(|cc| {
            display::watch(&cc.egui_ctx);
            Ok(Box::new(app::OscApp::new(cc)))
        }),
    )
}
