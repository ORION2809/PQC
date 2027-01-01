//! Puts the engine and the interface into one app, for phones and computers.
//!
//! The interface can only do two things here: run an engine command, and hear
//! the engine's events. Links open in the system's browser, files are saved
//! where the person says, and it gets the files that they drop on the window.

#[cfg(all(feature = "test-driver", not(debug_assertions)))]
compile_error!("the test driver lets other programs use the app, so a release can't have it");

#[cfg(windows)]
mod clipboard;
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[path = "clipboard_apple.rs"]
mod clipboard;
#[cfg(target_os = "linux")]
#[path = "clipboard_linux.rs"]
mod clipboard;
#[cfg(desktop)]
mod closing;
#[cfg(target_os = "ios")]
mod cover;
#[cfg(windows)]
mod credential;
#[cfg(target_os = "linux")]
mod desktop_keys;
#[cfg(feature = "test-driver")]
mod driver;
#[cfg(target_os = "linux")]
mod dropped;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "linux")]
mod memory;
#[cfg(any(windows, target_os = "macos", test))]
mod outside;
#[cfg(desktop)]
mod place;
mod saving;
mod secret;
#[cfg(all(feature = "test-driver", target_os = "android"))]
mod to_the_log;

use nacre_engine::Engine;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{OnceCell, broadcast::error::RecvError};

/// The engine, once the device secret is there.
#[derive(Default)]
struct Shell(OnceCell<Engine>);

impl Shell {
    /// Whoever clears a device whose key is gone needs an engine with a new one for that.
    async fn engine(&self, app: &AppHandle, command: &str) -> nacre_engine::Result<&Engine> {
        self.0
            .get_or_try_init(|| start(app, command == "app.forget"))
            .await
    }
}

/// Time Machine and iCloud would keep what was deleted or has disappeared here, for months. On a Mac the
/// key of the folder lies in the same backup. See docs/DECISIONS.md #314.
#[cfg(target_vendor = "apple")]
fn leave_out_of_backups(folder: &std::path::Path) -> Result<(), String> {
    use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let path = folder.to_str().ok_or("its name isn't text")?;
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    let yes = NSNumber::new_bool(true);
    // SAFETY: this key takes a number that says yes or no.
    let done =
        unsafe { url.setResourceValue_forKey_error(Some(&yes), NSURLIsExcludedFromBackupKey) };
    done.map_err(|error| error.to_string())
}

async fn start(app: &AppHandle, anew: bool) -> nacre_engine::Result<Engine> {
    let problem = |text: String| nacre_engine::Error::new("device_storage", text);
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| problem(error.to_string()))?;
    let secrets = secret::device_secrets(app, anew).await.map_err(|error| {
        tracing::error!("The device secret isn't available: {error}");
        if error.is::<secret::Gone>() {
            let words = "The key storage of this computer doesn’t have the key of Nacre.";
            return nacre_engine::Error::new("key_gone", words);
        }
        #[cfg(target_os = "linux")]
        if desktop_keys::is_missing(&*error) {
            return problem("Nacre keeps its key in the key storage of the desktop, and there is none here. Install GNOME Keyring or KWallet, sign in to the desktop again, and start Nacre.".into());
        }
        problem("This device’s key storage doesn’t answer. Unlock the device and try again.".into())
    })?;
    let folder = dir.join("engine");
    #[cfg(target_vendor = "apple")]
    if let Err(error) = leave_out_of_backups(&folder) {
        tracing::warn!("Backups of this device have a copy of the app's folder: {error}");
    }
    let storage = secret::Storage(app.clone());
    let engine = Engine::with_storage(&folder, secrets, Some(Box::new(storage)))?;
    let (app, mut events) = (app.clone(), engine.events());
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    #[cfg(target_os = "ios")]
                    if event.event == "app.state" && event.data["phase"] == "signed_out" {
                        empty_temporary_folder(false);
                    }
                    drop(app.emit("engine", event));
                }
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
    shell
        .engine(&app, &command)
        .await?
        .dispatch(&command, args)
        .await
}

/// What somebody pastes on Linux, where the web view keeps a picture to itself. Empty if it's none. The page asks only
/// when somebody has pressed the keys for it.
#[tauri::command]
async fn pasted_picture(app: tauri::AppHandle) -> tauri::ipc::Response {
    #[cfg(target_os = "linux")]
    let picture = {
        // Nobody presses keys in a window that isn't in front.
        let is_in_front = app
            .get_webview_window("main")
            .is_some_and(|window| window.is_focused().unwrap_or(false));
        if !is_in_front {
            return tauri::ipc::Response::new(Vec::new());
        }
        let (give, take) = tokio::sync::oneshot::channel();
        let _ = app.run_on_main_thread(move || {
            clipboard::picture(move |picture| drop(give.send(picture)));
        });
        // Whoever pressed the keys looks at the box, and does something else if nothing comes.
        let picture = tokio::time::timeout(std::time::Duration::from_secs(5), take).await;
        picture
            .ok()
            .and_then(Result::ok)
            .flatten()
            .unwrap_or_default()
    };
    #[cfg(not(target_os = "linux"))]
    let picture = {
        let _ = app;
        Vec::new()
    };
    tauri::ipc::Response::new(picture)
}

/// Copies the recovery key so that the system neither keeps it nor passes it on. False where it can't be told, and the
/// page copies it by itself then. An error where it can: another program can hold the clipboard for a moment, and
/// without its marks the key would stand in the history of what was copied.
#[tauri::command]
fn copy_secret(window: tauri::WebviewWindow, text: String) -> Result<bool, String> {
    #[cfg(windows)]
    {
        let own = window.hwnd().map_err(|error| error.to_string())?;
        clipboard::copy_secret(own.0, &text).map_err(|error| error.to_string())?;
        return Ok(true);
    }
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux"))]
    {
        let _ = window;
        let went = clipboard::copy_secret(&text);
        went.then_some(true)
            .ok_or_else(|| "another program holds the clipboard".to_owned())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "ios", target_os = "linux")))]
    {
        let _ = (window, text);
        Ok(false)
    }
}

/// The number of unread messages, for whoever doesn't see the window. The title of the page alone
/// stays inside it.
#[tauri::command]
fn show_unread(window: tauri::WebviewWindow, count: u32) {
    #[cfg(desktop)]
    {
        let title = match count {
            0 => "Nacre".to_owned(),
            count => format!("({count}) Nacre"),
        };
        let _ = window.set_title(&title);
        #[cfg(not(windows))]
        let _ = window.set_badge_count((count > 0).then_some(count.into()));
        #[cfg(windows)]
        let _ = window.set_overlay_icon((count > 0).then(unread_dot));
    }
    #[cfg(not(desktop))]
    let _ = (window, count);
}

/// The taskbar of Windows shows a small picture over the app's own, and no number.
#[cfg(any(windows, test))]
fn unread_dot() -> tauri::image::Image<'static> {
    const SIZE: u32 = 16;
    let dot = (0..SIZE * SIZE).flat_map(|at| {
        let from_middle = |at: u32| at as f32 - (SIZE as f32 - 1.0) / 2.0;
        let (x, y) = (from_middle(at % SIZE), from_middle(at / SIZE));
        let edge = (SIZE as f32 / 2.0 - x.hypot(y)).clamp(0.0, 1.0);
        [0xe5, 0x48, 0x4d, (edge * 255.0) as u8]
    });
    tauri::image::Image::new_owned(dot.collect(), SIZE, SIZE)
}

/// Whether this is the app's own page. The engine's events go to whatever page the window shows, so
/// it never shows another.
fn is_own_page(url: &tauri::Url) -> bool {
    let secure = cfg!(any(windows, target_os = "android"));
    match url.scheme() {
        // The interface is served inside the app, under a name that depends on the system.
        "tauri" => url.host_str() == Some("localhost"),
        "https" => secure && url.host_str() == Some("tauri.localhost") && url.port().is_none(),
        _ => false,
    }
}

/// The system's window for saving a file gets an empty one with its name, and leaves it behind.
#[cfg(target_os = "ios")]
fn remove_empty_files(app: &AppHandle) {
    let Ok(dir) = app.path().document_dir() else {
        return;
    };
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if file
            .metadata()
            .is_ok_and(|about| about.is_file() && about.len() == 0)
        {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// The web view of an iPhone copies each photo and file that somebody picks into the app's temporary folder, and takes
/// it away only when it ends by itself, which no app there ever does.
#[cfg(target_os = "ios")]
fn empty_temporary_folder(only_older: bool) {
    let now = std::time::SystemTime::now();
    let just_now = now - std::time::Duration::from_secs(60);
    let all = std::fs::read_dir(std::env::temp_dir());
    for one in all.into_iter().flatten().flatten() {
        let Ok(about) = one.metadata() else { continue };
        if only_older && about.modified().is_ok_and(|changed| changed > just_now) {
            continue;
        }
        let _ = if about.is_dir() {
            std::fs::remove_dir_all(one.path())
        } else {
            std::fs::remove_file(one.path())
        };
    }
}

/// The part that opens pictures, sound and films of others has no business in this person's files. The web views of the
/// other systems see to that by themselves. An AppImage has its own copy of the web view, which the sandbox wouldn't find,
/// and without these two programs the page wouldn't come up.
#[cfg(target_os = "linux")]
fn keep_the_page_in_a_sandbox() {
    // A program that is an AppImage itself and starts this one leaves these words behind, too.
    let is_moved = std::env::var_os("APPDIR").is_some_and(|folder| {
        std::env::current_exe().map_or(true, |here| here.starts_with(&folder))
    });
    if is_moved || !std::path::Path::new("/usr/bin/xdg-dbus-proxy").exists() {
        return;
    }
    // Some systems have it and don't let it work.
    let all =
        "--ro-bind / / --proc /proc --dev /dev --unshare-pid --unshare-uts --unshare-net true";
    let nothing = std::process::Stdio::null;
    let works = std::process::Command::new("/usr/bin/bwrap")
        .args(all.split(' '))
        .stdin(nothing())
        .stdout(nothing())
        .stderr(nothing())
        .status()
        .is_ok_and(|status| status.success());
    if works {
        // SAFETY: nothing else runs yet.
        unsafe { std::env::set_var("WEBKIT_FORCE_SANDBOX", "1") }
    }
}

fn own_pages_only<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("own-pages-only")
        .on_navigation(|_, url| is_own_page(url))
        .build()
}

/// The servers of a test stand on this computer, and an Android emulator knows it as 10.0.2.2.
/// The page of a release only talks to servers with a certificate.
#[cfg(debug_assertions)]
fn allow_test_servers<R: tauri::Runtime>(mut context: tauri::Context<R>) -> tauri::Context<R> {
    use tauri::utils::config::Csp;
    if let Some(Csp::Policy(policy)) = &mut context.config_mut().app.security.csp {
        let ours = "ws://127.0.0.1:* ws://10.0.2.2:* http://127.0.0.1:* http://10.0.2.2:*";
        *policy = policy.replace(" wss:;", &format!(" wss: {ours};"));
    }
    context
}

#[cfg(desktop)]
fn to_front(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        // While a window is minimized, Tauri only asks for it to come back there, and forgets that it's wanted in front.
        #[cfg(target_os = "linux")]
        {
            use gtk::prelude::GtkWindowExt;
            let there = window.clone();
            let _ = window.run_on_main_thread(move || {
                if let Ok(window) = there.gtk_window() {
                    window.deiconify();
                    window.present();
                }
            });
        }
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// The system can end the page's process when the memory runs out, or it can crash. The window would stay empty then,
/// and nothing would ring or be announced any more, because the page does that. A Mac does this by itself.
#[cfg(windows)]
fn page_comes_back(app: &AppHandle) {
    use std::{cell::Cell, time::Instant};
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PROCESS_FAILED_KIND,
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        },
        ProcessFailedEventHandler,
    };

    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let (again, app, began) = (window.clone(), app.clone(), Instant::now());
    let _ = window.with_webview(move |window| {
        let last = Cell::new(None::<Instant>);
        let gone = ProcessFailedEventHandler::create(Box::new(move |view, said| {
            let (Some(view), Some(said)) = (view, said) else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            // SAFETY: both are alive as long as this runs, and it runs on the thread that they belong to.
            unsafe { said.ProcessFailedKind(&mut kind)? };
            let is_over = last
                .get()
                .is_none_or(|last: Instant| last.elapsed().as_secs() > 15);
            // Then the whole web view is gone, and only a new start helps. One that goes right after that would do so
            // for ever.
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                && began.elapsed().as_secs() > 60
            {
                app.request_restart();
            }
            if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                return Ok(());
            }
            last.set(Some(Instant::now()));
            if is_over {
                // SAFETY: as above.
                unsafe { view.Reload()? };
            } else {
                let window = again.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(15));
                    let _ = window.reload();
                });
            }
            Ok(())
        }));
        let mut token = 0;
        // SAFETY: Tauri calls this on the window's own thread.
        if let Ok(view) = unsafe { window.controller().CoreWebView2() } {
            // SAFETY: as above.
            let _ = unsafe { view.add_ProcessFailed(&gone, &mut token) };
        }
    });
}

/// As above, for Linux.
#[cfg(target_os = "linux")]
fn page_comes_back(app: &AppHandle) {
    use std::{cell::Cell, time::Instant};
    use webkit2gtk::WebViewExt;

    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let _ = window.with_webview(|view| {
        let last = Cell::new(None::<Instant>);
        view.inner().connect_web_process_terminated(move |view, _| {
            // One that goes right after the start would do so for ever.
            let is_over = last.get().is_none_or(|last| last.elapsed().as_secs() > 15);
            last.set(Some(Instant::now()));
            if is_over {
                view.reload();
            } else {
                let view = view.clone();
                gtk::glib::timeout_add_seconds_local_once(15, move || view.reload());
            }
        });
    });
}

/// Threads have 2 MB each otherwise. Leaving a group, or a call that rings, went past that in a test, and then the whole
/// app is gone at once. Nothing is taken before it's used.
fn room_to_work() {
    let work = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(nacre_engine::STACK)
        .build();
    if let Ok(work) = work {
        tauri::async_runtime::set(work.handle().clone());
        // It works as long as the app is there.
        std::mem::forget(work);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    room_to_work();
    #[cfg(target_os = "linux")]
    memory::stays_here();
    #[cfg(target_os = "linux")]
    keep_the_page_in_a_sandbox();
    // With these another program could open a way into the page for debugging, past the app lock.
    #[cfg(windows)]
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("WEBVIEW2_") {
            // SAFETY: nothing else runs yet.
            unsafe { std::env::remove_var(name) }
        }
    }
    // The same on Linux, where it would even listen on a port that every account of this computer can reach.
    #[cfg(all(target_os = "linux", not(debug_assertions)))]
    for (name, _) in std::env::vars_os() {
        let written = name.to_string_lossy();
        if written.starts_with("TAURI_")
            || written.starts_with("WEBKIT_INSPECTOR")
            || written == "WEBKIT_INJECTED_BUNDLE_PATH"
            || written == "WEBKIT_GST_ALLOWED_URI_PROTOCOLS"
            || written == "GTK_DEBUG"
            || written == "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS"
        {
            // SAFETY: nothing else runs yet.
            unsafe { std::env::remove_var(name) }
        }
    }
    // Only this app's own words, and never what someone wrote. Warnings can name who is in a chat or a call, and on
    // a computer they'd stay in its log after signing out.
    let mut filter = "nacre_engine=error,nacre_app=warn";
    if cfg!(debug_assertions) {
        filter = "nacre_engine=warn,nacre_app=warn";
    }
    let filter = tracing_subscriber::EnvFilter::new(filter);
    // Nobody writes anything there that isn't made up.
    #[cfg(feature = "test-driver")]
    let filter = tracing_subscriber::EnvFilter::new("warn");
    #[cfg(debug_assertions)]
    let filter = tracing_subscriber::EnvFilter::try_from_env("NACRE_LOG").unwrap_or(filter);
    let words = tracing_subscriber::fmt().with_env_filter(filter);
    // Android throws away what an app says on its standard output.
    #[cfg(all(feature = "test-driver", target_os = "android"))]
    words
        .with_ansi(false)
        .with_writer(to_the_log::Log::default)
        .init();
    #[cfg(not(all(feature = "test-driver", target_os = "android")))]
    {
        // What an iPhone app says on its standard output doesn't get to whoever tests it.
        #[cfg(all(feature = "test-driver", debug_assertions))]
        if let Some(file) = std::env::var_os("NACRE_LOG_FILE").and_then(|file| {
            // An iPhone app may write only into its own folders.
            let own = std::env::temp_dir().join("nacre-engine.txt");
            std::fs::File::create(file)
                .or_else(|_| std::fs::File::create(own))
                .ok()
        }) {
            words
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init();
        } else {
            words.init();
        }
        #[cfg(not(all(feature = "test-driver", debug_assertions)))]
        words.init();
    }

    let context = tauri::generate_context!();
    #[cfg(debug_assertions)]
    let context = allow_test_servers(context);

    let builder = tauri::Builder::default();
    // Whoever is asked here has just pressed “call” or “record”. Windows would keep a “Block” for ever,
    // in a place that neither the app nor the system's settings show. Those settings still count.
    #[cfg(windows)]
    let builder = builder.on_permission_request(|_, kind| match kind {
        tauri::webview::PermissionKind::Microphone | tauri::webview::PermissionKind::Camera => {
            tauri::webview::PermissionResponse::Allow
        }
        _ => tauri::webview::PermissionResponse::Default,
    });
    // Two of them on the same files would each miss what the other one got. A Mac starts an app only once by
    // itself, and there any other user of the computer could answer in place of the first one.
    #[cfg(all(desktop, not(target_os = "macos")))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        to_front(app)
    }));
    #[cfg(feature = "test-driver")]
    let builder = builder
        .manage(driver::Line::default())
        .setup(|app| Ok(driver::start(app.handle().clone())?))
        .on_page_load(|_, load| driver::loaded(load.event()))
        .invoke_handler(tauri::generate_handler![
            engine,
            saving::save_begin,
            saving::save_part,
            saving::save_end,
            copy_secret,
            pasted_picture,
            show_unread,
            #[cfg(desktop)]
            closing::in_call,
            #[cfg(desktop)]
            closing::close_app,
            #[cfg(target_os = "ios")]
            cover::phone_looks,
            #[cfg(target_os = "ios")]
            cover::page_is_ready,
            #[cfg(target_os = "linux")]
            dropped::read_dropped,
            driver::test_answer
        ]);
    #[cfg(not(feature = "test-driver"))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        engine,
        saving::save_begin,
        saving::save_part,
        saving::save_end,
        copy_secret,
        pasted_picture,
        show_unread,
        #[cfg(desktop)]
        closing::in_call,
        #[cfg(desktop)]
        closing::close_app,
        #[cfg(target_os = "ios")]
        cover::phone_looks,
        #[cfg(target_os = "ios")]
        cover::page_is_ready,
        #[cfg(target_os = "linux")]
        dropped::read_dropped
    ]);
    #[cfg(desktop)]
    let builder = builder
        .manage(closing::InCall::default())
        .on_window_event(closing::on_window_event)
        .manage(place::Now::default())
        .on_window_event(place::on_window_event);
    #[cfg(target_os = "linux")]
    let builder = builder
        .manage(dropped::Dropped::default())
        .on_window_event(dropped::on_window_event);
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(secret::plugin())
        .plugin(own_pages_only())
        .manage(Shell::default())
        .manage(saving::Saving::default())
        .build(context)
        .expect("the window can be opened")
        .run(|_app, _event| {
            // Whoever clicks a notification wants to see the chat, and the page opens it.
            // Not on a Mac: there each one that waits would keep a thread, and ask the system twice a
            // second whether it was clicked. A click brings the app to the front there anyway.
            #[cfg(all(desktop, not(target_os = "macos")))]
            if matches!(_event, tauri::RunEvent::Ready) {
                use tauri_plugin_notification::NotificationExt;
                let app = _app.clone();
                let _ = _app.notification().on_action(move |_| to_front(&app));
            }
            #[cfg(any(windows, target_os = "linux"))]
            if matches!(_event, tauri::RunEvent::Ready) {
                page_comes_back(_app);
            }
            #[cfg(target_os = "macos")]
            if matches!(_event, tauri::RunEvent::Ready)
                && let Err(error) = closing::quit_asks_first(_app)
            {
                eprintln!("“Quit” in the menu doesn't ask first: {error}");
            }
            #[cfg(target_os = "macos")]
            if matches!(_event, tauri::RunEvent::Ready)
                && let Err(error) = mac::install(_app)
            {
                eprintln!("Notifications or “Quit” don't work as they should: {error}");
            }
            #[cfg(desktop)]
            match _event {
                tauri::RunEvent::Ready => place::back(_app),
                tauri::RunEvent::Exit => place::keep(_app),
                _ => (),
            }
            // Nobody comes back here to have it taken away.
            #[cfg(any(windows, target_os = "macos"))]
            if matches!(_event, tauri::RunEvent::Exit) {
                clipboard::clear_secret();
            }
            // Its window was closed, and someone clicks it in the Dock.
            #[cfg(target_os = "macos")]
            if matches!(_event, tauri::RunEvent::Reopen { .. })
                && let Some(window) = _app.get_webview_window("main")
            {
                let _ = window.show();
                to_front(_app);
            }
            #[cfg(target_os = "ios")]
            if matches!(_event, tauri::RunEvent::Ready) {
                cover::install();
                remove_empty_files(_app);
                empty_temporary_folder(true);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::is_own_page;

    /// The web view of Windows would keep the words that somebody searched for, unencrypted and also
    /// after signing out.
    #[test]
    fn the_web_view_remembers_nothing_that_was_typed() {
        for window in windows() {
            assert_eq!(window["generalAutofillEnabled"], false);
        }
    }

    /// Each system can have a file of its own, and it takes the place of the whole list.
    fn windows() -> Vec<serde_json::Value> {
        [
            include_str!("../tauri.conf.json"),
            include_str!("../tauri.linux.conf.json"),
            include_str!("../tauri.macos.conf.json"),
        ]
        .iter()
        .flat_map(|file| {
            let config: serde_json::Value = serde_json::from_str(file).unwrap();
            let windows = config["app"]["windows"].as_array().unwrap().clone();
            assert!(!windows.is_empty());
            windows
        })
        .collect()
    }

    /// The box for writing would lie behind the taskbar of a small laptop, and F5 would end a call.
    #[test]
    fn the_window_fits_the_screen_and_no_key_starts_the_page_again() {
        for window in windows() {
            assert_eq!(window["preventOverflow"], true);
            assert_eq!(window["browserAcceleratorKeys"], false);
        }
    }

    /// Without these a signed app never even asks for the microphone.
    #[test]
    fn a_signed_app_for_the_mac_may_ask_for_the_microphone_and_the_camera() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            config["bundle"]["macOS"]["entitlements"],
            "Entitlements.plist"
        );
        let rights = include_str!("../Entitlements.plist");
        for right in ["audio-input", "camera"] {
            assert!(rights.contains(&format!("com.apple.security.device.{right}</key>")));
        }
    }

    #[test]
    fn the_dot_on_the_taskbar_is_round() {
        let dot = super::unread_dot();
        let opaque = |x: usize, y: usize| dot.rgba()[(y * 16 + x) * 4 + 3];
        assert_eq!((opaque(0, 0), opaque(8, 8), opaque(15, 15)), (0, 255, 0));
    }

    #[test]
    fn the_window_shows_only_the_apps_own_page() {
        let own = |url: &str| is_own_page(&url.parse().unwrap());
        assert!(own(if cfg!(windows) {
            "https://tauri.localhost/"
        } else {
            "tauri://localhost/index.html#chat"
        }));
        for other in [
            "https://example.org/",
            "http://127.0.0.1:8666/",
            "http://tauri.localhost/",
            "https://tauri.localhost:8443/",
            "https://tauri.localhost.example.org/",
            "tauri://example.org/",
            "data:text/html,hello",
            "file:///etc/hosts",
        ] {
            assert!(!own(other), "{other}");
        }
    }
}
