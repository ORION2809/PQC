//! Saves a file where the person says. The page hears neither where that is nor writes anywhere else: on a phone the
//! plugin for files would open any address that the page names, the app's own files too.

use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use tauri::{AppHandle, State, Window, ipc::InvokeBody};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tauri_plugin_fs::{FsExt, OpenOptions};

struct Open {
    file: File,
    place: FilePath,
}

#[derive(Default)]
pub struct Saving(Mutex<HashMap<u32, Open>>);

impl Saving {
    fn take(&self, number: u32) -> Option<Open> {
        self.0.lock().expect("not poisoned").remove(&number)
    }

    fn set(&self, number: u32, open: Open) {
        self.0.lock().expect("not poisoned").insert(number, open);
    }
}

/// Asks where it should go. Nothing if the person changed their mind.
#[tauri::command]
pub async fn save_begin(
    app: AppHandle,
    window: Window,
    saving: State<'_, Saving>,
    name: String,
    secret: Option<bool>,
) -> Result<Option<u32>, String> {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    #[cfg(any(target_os = "android", windows))]
    let ending = name
        .rsplit_once('.')
        .map(|(_, ending)| ending.to_lowercase());
    let asks = app.dialog().file().set_file_name(name);
    // Without a kind, Android puts the number of a second one behind the ending: “photo.jpg (1)”.
    // One that it doesn't know changes nothing.
    #[cfg(target_os = "android")]
    let asks = match &ending {
        Some(ending) => asks.add_filter("", &[ending.as_str()]),
        None => asks,
    };
    // Windows takes the name as somebody types it. Without a kind, “holiday” for a photo is a file that nothing opens.
    #[cfg(windows)]
    let asks = match &ending {
        Some(ending)
            if ending.len() <= 5 && ending.chars().all(|one| one.is_ascii_alphanumeric()) =>
        {
            asks.add_filter(
                format!("{} file", ending.to_uppercase()),
                &[ending.as_str()],
            )
        }
        _ => asks,
    };
    #[cfg(desktop)]
    let asks = asks.set_parent(&window);
    let _ = window;
    let (say, answer) = tokio::sync::oneshot::channel();
    asks.save_file(move |place| drop(say.send(place)));
    let Some(place) = answer.await.ok().flatten() else {
        return Ok(None);
    };
    let mut how = OpenOptions::new();
    how.write(true).create(true).truncate(true);
    // Other accounts of this computer could read the recovery key otherwise.
    #[cfg(unix)]
    let secret = secret == Some(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt as _;
        how.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let file = app.fs().open(place.clone(), how);
    let file = file.map_err(|error| error.to_string())?;
    // One that was there before keeps its rights otherwise. A phone's own places know none.
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    // Now already: the app can end before the last part.
    mark(&place);
    saving.set(number, Open { file, place });
    Ok(Some(number))
}

/// The next part of it. Android hands everything over as text, and a film at once would need too much memory.
#[tauri::command]
pub async fn save_part(
    app: AppHandle,
    saving: State<'_, Saving>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let number = request.headers().get("number");
    let number = number.and_then(|number| number.to_str().ok()?.parse().ok());
    let bytes = match request.body() {
        InvokeBody::Raw(bytes) => Some(bytes.clone()),
        InvokeBody::Json(bytes) => serde_json::from_value(bytes.clone()).ok(),
    };
    let (Some(number), Some(bytes)) = (number, bytes) else {
        return Err("That isn't a part of a file".to_owned());
    };
    let Some(mut open) = saving.take(number) else {
        return Err("Nothing is being saved".to_owned());
    };
    let written = open.file.write_all(&bytes);
    if let Err(error) = written {
        close(&app, open);
        return Err(error.to_string());
    }
    saving.set(number, open);
    Ok(())
}

/// That was all.
#[tauri::command]
pub async fn save_end(
    app: AppHandle,
    saving: State<'_, Saving>,
    number: u32,
) -> Result<(), String> {
    let Some(open) = saving.take(number) else {
        return Err("Nothing is being saved".to_owned());
    };
    // On a stick or on another computer it takes until now that there was no space, and that can last.
    let (open, done) = tauri::async_runtime::spawn_blocking(move || {
        let done = all_of_it(&open.file);
        (open, done)
    })
    .await
    .map_err(|error| error.to_string())?;
    close(&app, open);
    done.map_err(|error| error.to_string())
}

/// Whoever reads “Saved” can pull the stick out.
fn all_of_it(file: &std::fs::File) -> std::io::Result<()> {
    use std::io::ErrorKind::{InvalidInput, Unsupported};
    match file.sync_all() {
        // Some places have no word for it.
        Err(error) if [InvalidInput, Unsupported].contains(&error.kind()) => Ok(()),
        done => done,
    }
}

/// Whoever opens it is asked before it starts as a program, also if only a part of it is there.
fn mark(place: &FilePath) {
    #[cfg(any(windows, target_os = "macos"))]
    if let Ok(path) = place.clone().into_path()
        && let Err(error) = crate::outside::mark(&path)
    {
        tracing::warn!("A saved file doesn't say that it came from elsewhere: {error}");
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = place;
}

fn close(app: &AppHandle, open: Open) {
    let Open { file, place } = open;
    drop(file);
    // Some systems take the mark away with what is written after it.
    mark(&place);
    #[cfg(target_os = "ios")]
    let _ = app.fs().stop_accessing_security_scoped_resource(place);
    #[cfg(not(target_os = "ios"))]
    let _ = (app, place);
}
