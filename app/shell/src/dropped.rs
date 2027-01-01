//! What someone drops on the window. The web view of Linux doesn't say which files they are, so the
//! window does. The page hears their names and gets what is in them, each once, and has no way to
//! read anything else: no folder, and nothing that isn't a file, like a device that never ends.

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

use tauri::{Emitter, Manager, State, WindowEvent, ipc::Response};

/// Twice what the server takes.
const MOST_BYTES: u64 = 200 * 1024 * 1024;
/// As many as the page sends at a time.
const MOST_FILES: usize = 20;

#[derive(Default)]
pub struct Dropped(Mutex<Vec<Option<PathBuf>>>);

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event else {
        return;
    };
    let (window, paths) = (window.clone(), paths.clone());
    // A file on another computer can take a while.
    std::thread::spawn(move || {
        let (links, paths) = links_in(paths);
        let all = paths.len();
        let mut files = only_files(paths);
        // Folders, for example.
        let left_out = all - files.len();
        let more = files.len().saturating_sub(MOST_FILES);
        files.truncate(MOST_FILES);
        let names: Vec<_> = files.iter().map(|path| name_of(path)).collect();
        let dropped = window.state::<Dropped>();
        *dropped.0.lock().unwrap() = files.into_iter().map(Some).collect();
        drop(window.emit(
            "dropped",
            serde_json::json!({ "names": names, "left_out": left_out, "more": more, "links": links }),
        ));
    });
}

#[tauri::command]
pub async fn read_dropped(index: usize, dropped: State<'_, Dropped>) -> Result<Response, String> {
    let path = {
        let mut files = dropped.0.lock().unwrap();
        files.get_mut(index).and_then(Option::take)
    };
    let path = path.ok_or("Nothing was dropped.")?;
    let read = tauri::async_runtime::spawn_blocking(move || read(&path, MOST_BYTES)).await;
    match read {
        Ok(Ok(bytes)) => Ok(Response::new(bytes)),
        _ => Err("That file can’t be read.".to_owned()),
    }
}

/// A link that somebody drags out of a browser comes as if it were a file.
fn links_in(paths: Vec<PathBuf>) -> (Vec<String>, Vec<PathBuf>) {
    let is_link = |path: &PathBuf| {
        let words = path.to_string_lossy();
        words.starts_with("https://") || words.starts_with("http://")
    };
    let (links, paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(is_link);
    let links = links.iter().map(|one| one.to_string_lossy().into_owned());
    (links.collect(), paths)
}

fn only_files(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().filter(|path| path.is_file()).collect()
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn read(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Some files are longer than they say.
    file.take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn only_files_are_taken_and_only_up_to_a_size() {
        let folder = std::env::temp_dir().join(format!("nacre-dropped-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let photo = folder.join("photo.jpg");
        fs::write(&photo, "12345").unwrap();

        let device = PathBuf::from("/dev/zero");
        let paths = vec![photo.clone(), folder.clone(), device, folder.join("none")];
        let (links, paths) = links_in([vec!["https://example.org/a?b=c".into()], paths].concat());
        assert_eq!(links, ["https://example.org/a?b=c"]);
        assert_eq!(paths.len(), 4);
        let files = only_files(paths);
        assert_eq!(files, [photo.clone()]);
        assert_eq!(name_of(&photo), "photo.jpg");

        assert_eq!(read(&photo, 5).unwrap(), b"12345");
        assert!(read(&photo, 4).is_err());
        assert!(read(Path::new("/dev/zero"), 5).is_err());
        assert!(read(&folder, 5).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
