//! Puts the engine and the interface into one app, for phones and computers.
//!
//! The interface can only do two things here: run an engine command, and hear
//! the engine's events. Links open in the system's browser, and files are saved
//! where the person says.

#[cfg(feature = "test-driver")]
mod driver;
mod secret;

use nacre_engine::Engine;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{OnceCell, broadcast::error::RecvError};

/// The engine, once the device secret is there.
#[derive(Default)]
struct Shell(OnceCell<Engine>);

impl Shell {
    async fn engine(&self, app: &AppHandle) -> nacre_engine::Result<&Engine> {
        self.0.get_or_try_init(|| start(app)).await
    }
}

async fn start(app: &AppHandle) -> nacre_engine::Result<Engine> {
    let problem = |text: String| nacre_engine::Error::new("device_storage", text);
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| problem(error.to_string()))?;
    let secret = secret::device_secret(app).await.map_err(|error| {
        tracing::error!("The device secret isn't available: {error}");
        problem("This device’s key storage doesn’t answer. Unlock the device and try again.".into())
    })?;
    let engine = Engine::new(&dir.join("engine"), secret)?;
    let (app, mut events) = (app.clone(), engine.events());
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => drop(app.emit("engine", event)),
                // The interface was too slow, so it has to look again.
                Err(RecvError::Lagged(_)) => {
                    let missed = nacre_engine::Event {
                        event: "app.missed_events",
                        data: Value::Null,
                    };
                    drop(app.emit("engine", missed));
                }
                Err(RecvError::Closed) => return,
            }
        }
    });
    Ok(engine)
}

#[tauri::command]
async fn engine(
    app: AppHandle,
    shell: State<'_, Shell>,
    command: String,
    args: Value,
) -> Result<Value, nacre_engine::Error> {
    shell.engine(&app).await?.dispatch(&command, args).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Only this app's own words, and never what someone wrote.
    let filter = tracing_subscriber::EnvFilter::try_from_env("NACRE_LOG")
        .unwrap_or_else(|_| "nacre_engine=warn,nacre_app=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let builder = tauri::Builder::default();
    // Two of them on the same files would each miss what the other one got.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }));
    #[cfg(feature = "test-driver")]
    let builder = builder
        .manage(driver::Line::default())
        .setup(|app| Ok(driver::start(app.handle().clone())?))
        .on_page_load(|_, load| driver::loaded(load.event()))
        .invoke_handler(tauri::generate_handler![engine, driver::test_answer]);
    #[cfg(not(feature = "test-driver"))]
    let builder = builder.invoke_handler(tauri::generate_handler![engine]);
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(secret::plugin())
        .manage(Shell::default())
        .run(tauri::generate_context!())
        .expect("the window can be opened");
}
