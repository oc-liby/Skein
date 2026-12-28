//! Persistent desktop window geometry and maximized state.
//!
//! The state lives alongside Skein's private data directory instead of relying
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
const MIN_VISIBLE_WIDTH: f64 = 120.0;
const MIN_VISIBLE_HEIGHT: f64 = 64.0;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorWorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

pub trait WindowGeometry {
    fn geometry_scale_factor(&self) -> f64;
    fn geometry_inner_size(&self) -> Option<PhysicalSize<u32>>;
    fn geometry_outer_position(&self) -> Option<PhysicalPosition<i32>>;
    fn geometry_is_maximized(&self) -> bool;
    fn geometry_is_minimized(&self) -> bool;
    fn geometry_work_areas(&self) -> Vec<MonitorWorkArea>;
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

            fn geometry_is_minimized(&self) -> bool {
                self.is_minimized().unwrap_or(false)
            }

            fn geometry_work_areas(&self) -> Vec<MonitorWorkArea> {
                self.available_monitors()
                    .map(|monitors| {
                        monitors
                            .into_iter()
                            .map(|monitor| {
                                let work_area = monitor.work_area();
                                MonitorWorkArea {
                                    x: work_area.position.x,
                                    y: work_area.position.y,
                                    width: work_area.size.width,
                                    height: work_area.size.height,
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default()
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
        let work_areas = window.geometry_work_areas();
        if saved_position_is_visible(&state, window.geometry_scale_factor(), &work_areas) {
            if let (Some(x), Some(y)) = (state.x, state.y) {
                window.geometry_set_position(x, y);
            }
        } else {
            window.geometry_center();
        }
        if state.maximized {
            window.geometry_maximize();
        }
    }

    pub fn capture<W: WindowGeometry>(&self, window: &W) {
        if window.geometry_is_minimized() {
            return;
        }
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
            eprintln!("skein-gui: failed to persist window state: {error}");
        }
    }
}

fn saved_position_is_visible(
    state: &WindowState,
    scale_factor: f64,
    work_areas: &[MonitorWorkArea],
) -> bool {
    let (Some(x), Some(y)) = (state.x, state.y) else {
        return false;
    };
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let left = (f64::from(x) * scale).round() as i64;
    let top = (f64::from(y) * scale).round() as i64;
    let right = left.saturating_add((f64::from(state.width) * scale).round() as i64);
    let bottom = top.saturating_add((f64::from(state.height) * scale).round() as i64);
    let min_visible_width = (MIN_VISIBLE_WIDTH * scale).round() as i64;
    let min_visible_height = (MIN_VISIBLE_HEIGHT * scale).round() as i64;
    work_areas.iter().any(|area| {
        let area_left = i64::from(area.x);
        let area_top = i64::from(area.y);
        let area_right = area_left.saturating_add(i64::from(area.width));
        let area_bottom = area_top.saturating_add(i64::from(area.height));
        let visible_width = right.min(area_right) - left.max(area_left);
        let visible_height = bottom.min(area_bottom) - top.max(area_top);
        visible_width >= min_visible_width && visible_height >= min_visible_height
    })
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
    use std::cell::{Cell, RefCell};

    struct FakeWindow {
        scale_factor: f64,
        inner_size: Cell<Option<PhysicalSize<u32>>>,
        outer_position: Cell<Option<PhysicalPosition<i32>>>,
        maximized: Cell<bool>,
        minimized: Cell<bool>,
        work_areas: Vec<MonitorWorkArea>,
        events: RefCell<Vec<String>>,
        center_calls: Cell<u32>,
    }

    impl FakeWindow {
        fn new(work_areas: Vec<MonitorWorkArea>) -> Self {
            Self {
                scale_factor: 1.0,
                inner_size: Cell::new(None),
                outer_position: Cell::new(None),
                maximized: Cell::new(false),
                minimized: Cell::new(false),
                work_areas,
                events: RefCell::new(Vec::new()),
                center_calls: Cell::new(0),
            }
        }
    }

    impl WindowGeometry for FakeWindow {
        fn geometry_scale_factor(&self) -> f64 {
            self.scale_factor
        }

        fn geometry_inner_size(&self) -> Option<PhysicalSize<u32>> {
            self.inner_size.get()
        }

        fn geometry_outer_position(&self) -> Option<PhysicalPosition<i32>> {
            self.outer_position.get()
        }

        fn geometry_is_maximized(&self) -> bool {
            self.maximized.get()
        }

        fn geometry_is_minimized(&self) -> bool {
            self.minimized.get()
        }

        fn geometry_work_areas(&self) -> Vec<MonitorWorkArea> {
            self.work_areas.clone()
        }

        fn geometry_center(&self) {
            self.center_calls.set(self.center_calls.get() + 1);
            self.events.borrow_mut().push("center".to_owned());
        }

        fn geometry_set_size(&self, width: u32, height: u32) {
            self.events
                .borrow_mut()
                .push(format!("size:{width}x{height}"));
        }

        fn geometry_set_position(&self, x: i32, y: i32) {
            self.events.borrow_mut().push(format!("position:{x},{y}"));
        }

        fn geometry_maximize(&self) {
            self.events.borrow_mut().push("maximize".to_owned());
        }

        fn geometry_unmaximize(&self) {
            self.events.borrow_mut().push("unmaximize".to_owned());
        }
    }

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
            "skein-gui-window-state-{}-{unique}",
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

    #[test]
    fn minimized_window_does_not_overwrite_saved_geometry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = WindowStateStore::load(dir.path());
        let expected = WindowState {
            width: 1180,
            height: 780,
            x: Some(160),
            y: Some(90),
            maximized: false,
        };
        *store
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = expected.clone();
        let window = FakeWindow::new(vec![MonitorWorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        }]);
        window.minimized.set(true);
        window.inner_size.set(Some(PhysicalSize::new(940, 640)));
        window
            .outer_position
            .set(Some(PhysicalPosition::new(-32_000, -32_000)));

        store.capture(&window);

        assert_eq!(store.snapshot(), expected);
        assert!(!store.dirty.load(Ordering::Acquire));
        assert!(window.events.borrow().is_empty());
    }

    #[test]
    fn apply_centers_when_saved_position_is_outside_all_work_areas() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = WindowStateStore::load(dir.path());
        *store
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = WindowState {
            width: 940,
            height: 640,
            x: Some(-32_000),
            y: Some(-32_000),
            maximized: false,
        };
        let window = FakeWindow::new(vec![MonitorWorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        }]);

        store.apply(&window);

        assert_eq!(window.center_calls.get(), 1);
        assert_eq!(
            window.events.borrow().as_slice(),
            ["size:940x640".to_owned(), "center".to_owned()]
        );
    }

    #[test]
    fn apply_keeps_position_visible_on_a_secondary_monitor() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = WindowStateStore::load(dir.path());
        *store
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = WindowState {
            width: 1180,
            height: 780,
            x: Some(2060),
            y: Some(120),
            maximized: false,
        };
        let window = FakeWindow::new(vec![
            MonitorWorkArea {
                x: 0,
                y: 0,
                width: 1920,
                height: 1040,
            },
            MonitorWorkArea {
                x: 1920,
                y: 0,
                width: 2560,
                height: 1400,
            },
        ]);

        store.apply(&window);

        assert_eq!(window.center_calls.get(), 0);
        assert_eq!(
            window.events.borrow().as_slice(),
            ["size:1180x780".to_owned(), "position:2060,120".to_owned()]
        );
    }

    #[test]
    fn apply_rejects_positions_with_only_a_sliver_visible() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = WindowStateStore::load(dir.path());
        *store
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = WindowState {
            width: 1180,
            height: 780,
            x: Some(1900),
            y: Some(100),
            maximized: false,
        };
        let window = FakeWindow::new(vec![MonitorWorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        }]);

        store.apply(&window);

        assert_eq!(window.center_calls.get(), 1);
        assert!(
            !window
                .events
                .borrow()
                .iter()
                .any(|event| event.starts_with("position:"))
        );
    }
}
