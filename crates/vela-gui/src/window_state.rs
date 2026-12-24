//! Persistent desktop window geometry and maximized state.
//!
//! The state lives alongside Vela's private data directory instead of relying
//! on an extra Tauri plugin, keeping the desktop shell self-contained.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Runtime};

const STATE_FILE: &str = "gui-window-state.json";
const DEFAULT_WIDTH: u32 = 1180;
const DEFAULT_HEIGHT: u32 = 780;
const MIN_WIDTH: u32 = 940;
const MIN_HEIGHT: u32 = 640;
const MAX_DIMENSION: u32 = 10_000;
const MAX_OFFSET: i32 = 32_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl WindowState {
    fn sanitized(mut self) -> Self {
        self.width = self.width.clamp(MIN_WIDTH, MAX_DIMENSION);
        self.height = self.height.clamp(MIN_HEIGHT, MAX_DIMENSION);
        self.x = self.x.map(|value| value.clamp(-MAX_OFFSET, MAX_OFFSET));
        self.y = self.y.map(|value| value.clamp(-MAX_OFFSET, MAX_OFFSET));
        if self.x.is_none() || self.y.is_none() {
            self.x = None;
            self.y = None;
        }
        self
    }
}

#[derive(Clone)]
pub struct WindowStateStore {
    path: PathBuf,
    state: Arc<Mutex<WindowState>>,
    dirty: Arc<AtomicBool>,
}

pub trait WindowGeometry {
    fn geometry_scale_factor(&self) -> f64;
    fn geometry_inner_size(&self) -> Option<PhysicalSize<u32>>;
    fn geometry_outer_position(&self) -> Option<PhysicalPosition<i32>>;
    fn geometry_is_maximized(&self) -> bool;
    fn geometry_center(&self);
    fn geometry_set_size(&self, width: u32, height: u32);
    fn geometry_set_position(&self, x: i32, y: i32);
    fn geometry_maximize(&self);
    fn geometry_unmaximize(&self);
}

macro_rules! impl_window_geometry {
    ($type:ident) => {
        impl<R: Runtime> WindowGeometry for tauri::$type<R> {
            fn geometry_scale_factor(&self) -> f64 {
                self.scale_factor().unwrap_or(1.0).max(0.1)
            }

            fn geometry_inner_size(&self) -> Option<PhysicalSize<u32>> {
                self.inner_size().ok()
            }

            fn geometry_outer_position(&self) -> Option<PhysicalPosition<i32>> {
                self.outer_position().ok()
            }

            fn geometry_is_maximized(&self) -> bool {
                self.is_maximized().unwrap_or(false)
            }

            fn geometry_center(&self) {
                let _ = self.center();
            }

            fn geometry_set_size(&self, width: u32, height: u32) {
                let _ = self.set_size(LogicalSize::new(width as f64, height as f64));
            }

            fn geometry_set_position(&self, x: i32, y: i32) {
                let _ = self.set_position(LogicalPosition::new(x as f64, y as f64));
            }

            fn geometry_maximize(&self) {
                let _ = self.maximize();
            }

            fn geometry_unmaximize(&self) {
                let _ = self.unmaximize();
            }
        }
    };
}

impl_window_geometry!(Window);
impl_window_geometry!(WebviewWindow);

impl WindowStateStore {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(STATE_FILE);
        let state = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<WindowState>(&bytes).ok())
            .unwrap_or_default()
            .sanitized();
        Self {
            path,
            state: Arc::new(Mutex::new(state)),
            dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> WindowState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn apply<W: WindowGeometry>(&self, window: &W) {
        let state = self.snapshot();
        window.geometry_set_size(state.width, state.height);
        if let (Some(x), Some(y)) = (state.x, state.y) {
            window.geometry_set_position(x, y);
        }
        if state.maximized {
            window.geometry_maximize();
        }
    }

    pub fn capture<W: WindowGeometry>(&self, window: &W) {
        let maximized = window.geometry_is_maximized();
        let scale = window.geometry_scale_factor();
        let mut next = self.snapshot();
        let previous = next.clone();
        next.maximized = maximized;

        if !maximized {
            if let Some(size) = window.geometry_inner_size() {
                next.width =
                    ((size.width as f64 / scale).round() as u32).clamp(MIN_WIDTH, MAX_DIMENSION);
                next.height =
                    ((size.height as f64 / scale).round() as u32).clamp(MIN_HEIGHT, MAX_DIMENSION);
            }
            if let Some(position) = window.geometry_outer_position() {
                next.x = Some(
                    ((position.x as f64 / scale).round() as i32).clamp(-MAX_OFFSET, MAX_OFFSET),
                );
                next.y = Some(
                    ((position.y as f64 / scale).round() as i32).clamp(-MAX_OFFSET, MAX_OFFSET),
                );
            }
        }

        if next != previous {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = next;
            self.dirty.store(true, Ordering::Release);
        }
    }

    pub fn reset<W: WindowGeometry>(&self, window: &W) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = WindowState::default();
        self.dirty.store(true, Ordering::Release);
        drop(guard);
        self.flush();
        window.geometry_unmaximize();
        self.apply(window);
        window.geometry_center();
    }

    pub fn flush(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let state = self.snapshot();
        if let Err(error) = write_state_atomic(&self.path, &state) {
            self.dirty.store(true, Ordering::Release);
            eprintln!("vela-gui: failed to persist window state: {error}");
        }
    }
}

fn write_state_atomic(path: &Path, state: &WindowState) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    #[cfg(windows)]
    {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
    fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_invalid_sizes_and_partial_positions() {
        let state = WindowState {
            width: 10,
            height: 99_999,
            x: Some(42),
            y: None,
            maximized: true,
        }
        .sanitized();
        assert_eq!(state.width, MIN_WIDTH);
        assert_eq!(state.height, MAX_DIMENSION);
        assert_eq!(state.x, None);
        assert_eq!(state.y, None);
        assert!(state.maximized);
    }

    #[test]
    fn persists_and_reloads_state() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "vela-gui-window-state-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let store = WindowStateStore::load(&dir);
        let expected = WindowState {
            width: 1440,
            height: 900,
            x: Some(120),
            y: Some(80),
            maximized: false,
        };
        *store
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = expected.clone();
        store.dirty.store(true, Ordering::Release);
        store.flush();

        let reloaded = WindowStateStore::load(&dir);
        assert_eq!(reloaded.snapshot(), expected);
        let _ = fs::remove_dir_all(&dir);
    }
}
