//! Where the window was, and how large. Elsewhere than on a Mac the app ends with its window, so without this
//! it would begin at the same size and in the same place every day.

use std::{fs, path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Window, WindowEvent};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Place {
    /// In the units of the page, because another screen can have smaller dots.
    width: f64,
    height: f64,
    x: i32,
    y: i32,
    fills_screen: bool,
}

#[derive(Default)]
pub struct Now(Mutex<Option<Place>>);

fn file(app: &AppHandle) -> Option<PathBuf> {
    Some(app.path().app_config_dir().ok()?.join("window.json"))
}

/// As much of the window has to be on a screen that somebody can take hold of it at the top.
const SEEN: (i64, i64) = (120, 40);

fn is_on(place: &Place, (at, size): (PhysicalPosition<i32>, PhysicalSize<u32>), dots: f64) -> bool {
    let (left, top) = (i64::from(place.x), i64::from(place.y));
    let right = left + (place.width * dots) as i64;
    let (from, to) = (i64::from(at.x), i64::from(at.x) + i64::from(size.width));
    let (above, below) = (i64::from(at.y), i64::from(at.y) + i64::from(size.height));
    right.min(to) - left.max(from) >= SEEN.0 && top >= above && top + SEEN.1 <= below
}

/// After a start. A screen that was there yesterday can be gone.
pub fn back(app: &AppHandle) {
    let read = file(app).and_then(|file| fs::read(file).ok());
    let Some(place) = read.and_then(|read| serde_json::from_slice::<Place>(&read).ok()) else {
        return;
    };
    // A window that fills the screen from the start never says how large it would be otherwise.
    *app.state::<Now>().0.lock().unwrap() = Some(place);
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let screens = window.available_monitors().unwrap_or_default();
    let mut there = screens.iter().filter(|screen| {
        is_on(
            &place,
            (*screen.position(), *screen.size()),
            screen.scale_factor(),
        )
    });
    if let Some(screen) = there.next() {
        let largest = screen.size().to_logical::<f64>(screen.scale_factor());
        let _ = window.set_position(PhysicalPosition::new(place.x, place.y));
        let _ = window.set_size(LogicalSize::new(
            place.width.clamp(360.0, largest.width.max(360.0)),
            place.height.clamp(520.0, largest.height.max(520.0)),
        ));
    }
    if place.fills_screen {
        let _ = window.maximize();
    }
}

pub fn on_window_event(window: &Window, event: &WindowEvent) {
    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => note(window),
        WindowEvent::CloseRequested { .. } => keep(window.app_handle()),
        _ => (),
    }
}

fn note(window: &Window) {
    let is = |answer: tauri::Result<bool>| answer.unwrap_or(false);
    if is(window.is_minimized()) || is(window.is_fullscreen()) || !is(window.is_visible()) {
        return;
    }
    let now = window.state::<Now>();
    let mut now = now.0.lock().unwrap();
    if is(window.is_maximized()) {
        // What it goes back to stays as it was.
        now.get_or_insert_default().fills_screen = true;
        return;
    }
    let (Ok(size), Ok(at), Ok(dots)) = (
        window.inner_size(),
        window.outer_position(),
        window.scale_factor(),
    ) else {
        return;
    };
    let size = size.to_logical::<f64>(dots);
    *now = Some(Place {
        width: size.width,
        height: size.height,
        x: at.x,
        y: at.y,
        fills_screen: false,
    });
}

pub fn keep(app: &AppHandle) {
    let Some(place) = *app.state::<Now>().0.lock().unwrap() else {
        return;
    };
    let Some(file) = file(app) else { return };
    if let Some(folder) = file.parent() {
        let _ = fs::create_dir_all(folder);
    }
    if let Ok(words) = serde_json::to_vec(&place) {
        let _ = fs::write(file, words);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_only_comes_back_to_a_screen_that_is_there() {
        let at = |x, y| Place {
            width: 1000.0,
            height: 700.0,
            x,
            y,
            fills_screen: false,
        };
        let screen = (PhysicalPosition::new(0, 0), PhysicalSize::new(1920, 1080));
        let beside = (
            PhysicalPosition::new(1920, 0),
            PhysicalSize::new(1920, 1080),
        );
        assert!(is_on(&at(100, 50), screen, 1.0));
        assert!(is_on(&at(2000, 50), beside, 1.0));
        // The second screen was taken away.
        assert!(!is_on(&at(2000, 50), screen, 1.0));
        // Only a strip of it would show, or not the top, by which it's moved.
        assert!(!is_on(&at(1850, 50), screen, 1.0));
        assert!(!is_on(&at(100, -300), screen, 1.0));
        assert!(!is_on(&at(100, 1060), screen, 1.0));
        // A little over the left edge is fine.
        assert!(is_on(&at(-200, 50), screen, 1.0));
    }
}
