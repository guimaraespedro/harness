//! Test-only driver (cargo feature `automation`, env `HARNESS_APP_AUTOMATION=<dir>`):
//! every `<dir>/*.js` file is run in the page, every `<dir>/*.shot` file saves a snapshot
//! of the page as `<dir>/<name>.tiff`, every `<dir>/*.size` file (`WIDTHxHEIGHT`) resizes
//! the window; each file is deleted once handled. Lets the built
//! app be checked (clicks, typing, screenshots) without screen-recording or accessibility
//! permissions. Not compiled into normal builds.

use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager};

pub const ENV: &str = "HARNESS_APP_AUTOMATION";

pub fn start(app: AppHandle) {
    let Some(dir) = std::env::var_os(ENV)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    // A covered window isn't drawn (WebKit pauses it); keep it visible while driven.
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_always_on_top(true);
    }
    std::thread::spawn(move || loop {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        files.sort();
        for f in files {
            match f.extension().and_then(|e| e.to_str()) {
                Some("js") => {
                    let js = std::fs::read_to_string(&f).unwrap_or_default();
                    let _ = std::fs::remove_file(&f);
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.eval(&js);
                    }
                }
                Some("size") => {
                    let text = std::fs::read_to_string(&f).unwrap_or_default();
                    let _ = std::fs::remove_file(&f);
                    let wh = text.trim().split_once('x').and_then(|(w, h)| {
                        Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?))
                    });
                    if let (Some((w, h)), Some(win)) = (wh, app.get_webview_window("main")) {
                        let _ = win.set_size(tauri::LogicalSize::new(w, h));
                    }
                }
                Some("shot") => {
                    let _ = std::fs::remove_file(&f);
                    let out = f.with_extension("tiff");
                    snapshot(&app, &out);
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    });
}

fn snapshot(app: &AppHandle, out: &Path) {
    use block2::RcBlock;
    use objc2_app_kit::NSImage;
    use objc2_foundation::{NSError, NSString};
    use objc2_web_kit::WKWebView;
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let out = out.display().to_string();
    let _ = w.with_webview(move |wv| {
        let view = wv.inner() as *const WKWebView;
        let done = RcBlock::new(move |img: *mut NSImage, _err: *mut NSError| {
            if img.is_null() {
                return;
            }
            let img = unsafe { &*img };
            if let Some(data) = img.TIFFRepresentation() {
                data.writeToFile_atomically(&NSString::from_str(&out), true);
            }
        });
        unsafe { (*view).takeSnapshotWithConfiguration_completionHandler(None, &done) };
    });
}
