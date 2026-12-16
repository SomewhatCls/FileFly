//! Debug-only GUI simulator (`FILEFLY_MOCK_REMOVABLE=ok|large|readonly|fail`).

use super::*;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    Large,
    ReadOnly,
    Fail,
}

struct MockState {
    mode: Mode,
    label: String,
    fs: String,
    total: u64,
    used: u64,
    ejected: bool,
}

fn mode_from_env() -> Option<Mode> {
    let val = std::env::var("FILEFLY_MOCK_REMOVABLE").ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "ok" | "usb" | "true" => Some(Mode::Ok),
        "large" | "128g" => Some(Mode::Large),
        "readonly" | "locked" | "wp" => Some(Mode::ReadOnly),
        "fail" | "inuse" => Some(Mode::Fail),
        _ => None,
    }
}

fn state() -> Option<&'static Mutex<MockState>> {
    static STATE: OnceLock<Option<Mutex<MockState>>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            let mode = mode_from_env()?;
            let st = match mode {
                Mode::Ok => MockState {
                    mode,
                    label: "MOCK_USB".to_owned(),
                    fs: "FAT32".to_owned(),
                    total: 32 * GIB,
                    used: 14_200_000_000,
                    ejected: false,
                },
                Mode::Large => MockState {
                    mode,
                    label: "MOCK_128G".to_owned(),
                    fs: "exFAT".to_owned(),
                    total: 128 * GIB,
                    used: 42_500_000_000,
                    ejected: false,
                },
                Mode::ReadOnly => MockState {
                    mode,
                    label: "MOCK_SD".to_owned(),
                    fs: "FAT32".to_owned(),
                    total: 16 * GIB,
                    used: 3_100_000_000,
                    ejected: false,
                },
                Mode::Fail => MockState {
                    mode,
                    label: "MOCK_BUSY".to_owned(),
                    fs: "NTFS".to_owned(),
                    total: 32 * GIB,
                    used: 5_400_000_000,
                    ejected: false,
                },
            };
            Some(Mutex::new(st))
        })
        .as_ref()
}

pub(crate) fn mock_mount_point() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from("R:\\")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/media/mock-usb")
    }
}

pub(crate) fn is_mock_mount(path: &Path) -> bool {
    state().is_some() && path_on_drive(path, &mock_mount_point())
}

/// Returns a simulated removable `DriveInfo` when `FILEFLY_MOCK_REMOVABLE` is set.
pub(crate) fn mock_drive() -> Option<DriveInfo> {
    let g = state()?.lock().ok()?;
    if g.ejected {
        return None;
    }
    Some(DriveInfo {
        mount_point: mock_mount_point(),
        name: g.label.clone(),
        total: g.total,
        available: g.total.saturating_sub(g.used),
        kind: DriveKind::Removable,
        letter_root: None,
    })
}

pub(crate) fn probe_mock(mount_point: &Path) -> Option<VolumeProbe> {
    if !is_mock_mount(mount_point) {
        return None;
    }
    let g = state()?.lock().ok()?;
    Some(VolumeProbe {
        current_fs: Some(g.fs.clone()),
        current_label: g.label.clone(),
        capacity: g.total,
        used: g.used,
        bus_label: Some(if g.mode == Mode::ReadOnly { "SD (Simulated)" } else { "USB (Simulated)" }.to_owned()),
        write_protected: g.mode == Mode::ReadOnly,
        volume_id: Some("mock-volume-id-0001".to_owned()),
        unsafe_reason: None,
    })
}

pub(crate) fn run_mock_format(
    req: &FormatRequest,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(FormatProgress),
) -> Result<(), String> {
    let Some(mtx) = state() else {
        return Err("Simulated drive is no longer available.".to_owned());
    };
    let mode = mtx.lock().map(|g| g.mode).unwrap_or(Mode::Ok);
    if mode == Mode::ReadOnly {
        return Err("Drive is write-protected.".to_owned());
    }
    on_progress(FormatProgress { percent: Some(0), phase: "Preparing volume…".to_owned() });
    let steps = if req.quick { 20 } else { 60 };
    for i in 1..=steps {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err("Format cancelled.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(90));
        let pct = ((i as f32 / steps as f32) * 100.0).round() as u8;
        if mode == Mode::Fail && pct >= 35 {
            return Err("Drive is in use by another program. Close open files on it and try again.".to_owned());
        }
        let phase = if pct < 15 {
            "Locking volume…".to_owned()
        } else if pct < 90 {
            format!("Formatting as {}…", req.fs.label())
        } else {
            "Creating file system structures…".to_owned()
        };
        on_progress(FormatProgress { percent: Some(pct), phase });
    }
    if let Ok(mut g) = mtx.lock() {
        g.label = req.label.clone();
        g.fs = req.fs.label().to_owned();
        g.used = 0;
    }
    Ok(())
}

pub(crate) fn eject_mock(mount_point: &Path) -> Option<Result<(), String>> {
    if !is_mock_mount(mount_point) {
        return None;
    }
    let mtx = state()?;
    std::thread::sleep(Duration::from_millis(250));
    let Ok(mut g) = mtx.lock() else {
        return Some(Err("Simulated drive is no longer available.".to_owned()));
    };
    if g.mode == Mode::Fail {
        return Some(Err(
            "Drive is in use by another program. Close open files on it and try again.".to_owned(),
        ));
    }
    g.ejected = true;
    Some(Ok(()))
}
