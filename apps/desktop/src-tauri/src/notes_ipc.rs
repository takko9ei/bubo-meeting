// Exercise the real command router and store. Tauri's window runtime is a mock:
// this does not simulate AppKit termination or touch the user's data directory.
use super::*;
use bubo_core::store::Store;
use serde_json::{Value, json};
use tauri::{ipc::CallbackFn, test, webview::InvokeRequest};

#[test]
fn save_acknowledges_committed_notes_and_rejects_a_missing_meeting() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, store) = AppPaths::open(dir.path()).unwrap();
    let id = store.create_meeting("甲", 1).unwrap().id;
    let other = store.create_meeting("乙", 2).unwrap().id;
    let app = test::mock_builder()
        .manage(Desktop {
            paths,
            store: Mutex::new(store),
            activity: Mutex::default(),
        })
        .invoke_handler(tauri::generate_handler![
            commands::save_notes,
            commands::open_meeting
        ])
        .build(test::mock_context(test::noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let invoke = |cmd: &str, body: Value| {
        test::get_ipc_response(
            &window,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: body.into(),
                headers: Default::default(),
                invoke_key: test::INVOKE_KEY.into(),
            },
        )
    };
    let text = "尚未决定。金曜は候補";
    invoke("save_notes", json!({"meeting": id, "text": text})).unwrap();
    // A fresh connection must see the last acknowledged edit immediately.
    let mut reopened = Store::open(
        dir.path().join("meetings.sqlite3"),
        dir.path().join("meetings"),
    )
    .unwrap();
    assert_eq!(reopened.meeting_data(id).unwrap().notes[0].text, text);
    assert!(invoke("save_notes", json!({"meeting": -1, "text": "失敗"})).is_err());
    let view = invoke("open_meeting", json!({"meeting": id}))
        .unwrap()
        .deserialize::<Value>()
        .unwrap();
    assert_eq!(view["notes"][0]["text"], text);
    assert!(reopened.meeting_data(other).unwrap().notes.is_empty());
}
