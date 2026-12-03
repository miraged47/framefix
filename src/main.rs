//! FrameFix masaüstü uygulaması.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;

use eframe::egui;
use std::path::PathBuf;

fn main() -> eframe::Result {
    // Finder'dan açılınca stdout/stderr olmayabilir; panik mesajını dosyaya da yaz
    std::panic::set_hook(Box::new(|info| {
        let when = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let msg = format!(
            "FrameFix {} çöktü (unix zamanı {when})\niş parçacığı: {:?}\n{info}\n\n{}",
            env!("CARGO_PKG_VERSION"),
            std::thread::current().name().unwrap_or("?"),
            std::backtrace::Backtrace::force_capture()
        );
        eprintln!("{msg}");
        if let Some(home) = std::env::var_os("HOME") {
            let _ = std::fs::write(PathBuf::from(home).join(".framefix-crash.log"), msg);
        }
    }));
    #[cfg(target_os = "macos")]
    clear_bundle_quarantine();
    let initial = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .find(|p| p.is_file());
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon_256.png")).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("FrameFix")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([1080.0, 680.0])
        .with_drag_and_drop(true);
    if let Some(i) = icon {
        viewport = viewport.with_icon(i);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "FrameFix",
        options,
        Box::new(move |cc| Ok(Box::new(gui::FrameFixApp::new(cc, initial)))),
    )
}

/// İndirilen uygulamada gömülü ffmpeg karantinada kalabilir ve macOS onu
/// çalıştırmayı engeller. Uygulama açılabildiyse kullanıcı onu onaylamıştır;
/// gömülü araçların karantina işaretini kaldırırız (hata olursa yok sayılır).
#[cfg(target_os = "macos")]
fn clear_bundle_quarantine() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.canonicalize().unwrap_or(exe);
    let Some(macos_dir) = exe.parent() else { return };
    let bin = macos_dir.join("../Resources/bin");
    if bin.is_dir() {
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&bin)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
