//! Everything the other modules need in scope: external crates, std items and the crate's own
//! shared types. Each module starts with `use crate::prelude::*;`.
#![allow(unused_imports)]

pub(crate) use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Id, Layout, Margin, Rect,
    RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
pub(crate) use egui::containers::scroll_area::{DragScroll, ScrollSource};
pub(crate) use jwalk::{Parallelism, WalkDir};
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use std::cell::Cell;
pub(crate) use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
pub(crate) use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque, hash_map::DefaultHasher},
    fs,
    fs::File,
    io,
    hash::{Hash, Hasher},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering as AO},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, SystemTime},
};
pub(crate) use sysinfo::System;

pub(crate) use num_format::{Locale, ToFormattedString};

pub(crate) use crate::drives::{
    DriveInfo, DriveKind, OpticalAction,
    DriveWatchCtl,
    clean_path, close_tray_optical, eject_optical, is_network_path, is_optical_path, load_drives,
    path_available, path_under_mount, play_optical, run_optical, spawn_watcher,
};
#[cfg(windows)]
pub(crate) use crate::drives::{burn_disc_image, mount_disc_image, open_drive_properties};
pub(crate) use crate::peers::{Peers, WinInfo, cursor_screen_pos, now_ms};
pub(crate) use crate::waker::Waker;
// Sibling crate modules that are referenced by path (`trashbin::Item`, `defaultapp::is_default()`, ...).
pub(crate) use crate::{default_app, trash_bin};

pub(crate) use crate::app::*;
pub(crate) use crate::backdrop_blur::*;
pub(crate) use crate::data::*;
pub(crate) use crate::drag_drop::*;
pub(crate) use crate::elevate::*;
// Global re-exports of the helper modules.
pub(crate) use crate::fsops::*;
pub(crate) use crate::git::*;
pub(crate) use crate::icons::*;
pub(crate) use crate::indexer::*;
pub(crate) use crate::messages::*;
pub(crate) use crate::ops::*;
pub(crate) use crate::quick::*;
pub(crate) use crate::search::*;
pub(crate) use crate::settings::*;
pub(crate) use crate::startup::*;
pub(crate) use crate::theme::*;
// Sibling crate modules that are referenced by path (`trashbin::Item`, `defaultapp::is_default()`, ...).
pub(crate) use crate::ui::picker;
pub(crate) use crate::ui::*;
pub(crate) use crate::update::*;
pub(crate) use crate::lnk_resolver;
