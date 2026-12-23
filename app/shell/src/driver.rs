//! Lets a test use the interface inside the real app, on an emulator too.
//!
//! Only there with the feature `test-driver`, which no release turns on: it
//! runs whatever the test program sends. The app connects out to the test
//! program, gets lines like `{"id": 1, "script": "document.title"}` and sends
//! back `{"id": 1, "ok": "Nacre"}`.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpStream,
    sync::Mutex,
    time::Duration,
};

use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

#[derive(Default)]
pub struct Line(Mutex<Option<TcpStream>>);

#[derive(Deserialize)]
struct Ask {
    id: u64,
    script: String,
}

fn address() -> String {
    let built_in = option_env!("NACRE_TEST_DRIVER").unwrap_or("127.0.0.1:4999");
    std::env::var("NACRE_TEST_DRIVER").unwrap_or_else(|_| built_in.to_owned())
}

pub fn start(app: AppHandle) -> tauri::Result<()> {
    #[cfg(desktop)]
    if let (Ok(size), Some(window)) = (
        std::env::var("NACRE_TEST_SIZE"),
        app.get_webview_window("main"),
    ) {
        let (width, height) = size.split_once('x').expect("a size like 390x844");
        window.set_size(tauri::LogicalSize::new(
            width.parse().unwrap_or(390.0),
            height.parse().unwrap_or(844.0),
        ))?;
    }
    std::thread::spawn(move || {
        loop {
            if let Ok(stream) = TcpStream::connect(address()) {
                let lines = BufReader::new(stream.try_clone().expect("a second handle"));
                *app.state::<Line>().0.lock().unwrap() = Some(stream);
                for ask in lines.lines().map_while(Result::ok) {
                    let Ok(Ask { id, script }) = serde_json::from_str(&ask) else {
                        continue;
                    };
                    let Some(window) = app.get_webview_window("main") else {
                        continue;
                    };
                    let _ = window.eval(format!(
                        "(async () => {{
                            const send = (answer) => window.__TAURI_INTERNALS__.invoke('test_answer', {{ answer: {{ id: {id}, ...answer }} }})
                            try {{ send({{ ok: (await ({script})) ?? null }}) }} catch (error) {{ send({{ error: String(error) }}) }}
                        }})()"
                    ));
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    Ok(())
}

#[tauri::command]
pub fn test_answer(line: State<'_, Line>, answer: Value) {
    if let Some(stream) = line.0.lock().unwrap().as_mut() {
        let _ = writeln!(stream, "{answer}");
    }
}
