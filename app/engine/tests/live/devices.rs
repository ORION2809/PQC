//! Someone adds a device to the account.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::{Between, Device, PASSWORD, forger::Liar, register, server};

/// The other devices learn of it, also if the server keeps quiet about it, until the user says that
/// it's theirs. The question itself comes an hour later.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_device_is_news_until_its_owner_knows_it() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let (alice, alice_id, recovery) = register(&liar.address, "alice").await;
    liar.tell(|path, answer| {
        if path.split('?').next().unwrap().ends_with("/v3/devices") {
            answer["devices"]
                .as_array_mut()
                .unwrap()
                .retain(|one| one["display_name"] != "Thief");
        }
    });
    let list = alice.run("trust.devices", json!({})).await;
    assert_eq!(list["devices"].as_array().unwrap().len(), 1, "{list:#}");

    let other = Device::new().await;
    let login =
        json!({ "server": server, "username": alice_id, "password": PASSWORD, "device": "Thief" });
    other.run("account.login", login).await;
    other
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let other_id = other.run("app.state", json!({})).await["device_id"].clone();
    let find = |list: &Value| -> Option<Value> {
        let all = list["devices"].as_array().unwrap();
        all.iter().find(|one| one["id"] == other_id).cloned()
    };
    let list = alice
        .until("the new device", "trust.devices", json!({}), |list| {
            find(list).is_some_and(|one| one["added"].is_u64())
        })
        .await;
    let found = find(&list).unwrap();
    assert_eq!(
        (&found["approved"], &found["this"]),
        (&json!(true), &json!(false))
    );
    let state = alice.run("app.state", json!({})).await;
    assert_eq!(state["new_devices"], json!([]));

    // For the new one, the first is no news.
    let list = other.run("trust.devices", json!({})).await;
    for one in list["devices"].as_array().unwrap() {
        assert_eq!(one["added"], Value::Null, "{list:#}");
    }

    let known = json!({ "devices": [other_id] });
    alice.run("trust.know_devices", known).await;
    let list = alice.run("trust.devices", json!({})).await;
    assert_eq!(find(&list).unwrap()["added"], Value::Null);

    // The server hides it well while the list is open, and gives it out again afterwards.
    let hidden = other_id.as_str().unwrap().to_owned();
    liar.tell(move |path, answer| {
        let all = answer["devices"].as_array_mut();
        if let Some(all) = all.filter(|_| path.contains("/v3/devices")) {
            all.retain(|one| one["device_id"] != hidden);
        }
        let all = answer["device_keys"].as_object_mut();
        for one in all.into_iter().flat_map(|all| all.values_mut()) {
            one.as_object_mut().unwrap().remove(&hidden);
        }
    });
    let list = alice.run("trust.devices", json!({})).await;
    assert!(find(&list).is_none(), "{list:#}");
    liar.tell(|_, _| ());
    // With one more device, the app asks for the keys again.
    let third = Device::new().await;
    let login = json!({ "server": server, "username": alice_id, "password": PASSWORD });
    third.run("account.login", login).await;
    alice
        .until("the news", "trust.devices", json!({}), |list| {
            find(list).is_some_and(|one| one["added"].is_u64())
        })
        .await;
}

/// Nothing gets through any more once the password is changed, as if the app were closed there. The
/// other devices are out all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_password_that_is_cut_short_leaves_nobody_else_in() {
    let Some(server) = server() else { return };
    let between = Between::new(&server).await;
    let (phone, user, recovery) = register(&between.address, "phone").await;
    let mut laptop = Device::new().await;
    let login = json!({ "server": server, "username": user, "password": PASSWORD });
    laptop.run("account.login", login).await;
    laptop
        .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
        .await;
    let changed = AtomicBool::new(false);
    between.set(move |request| {
        changed.fetch_or(request.ends_with("/account/password"), Ordering::SeqCst);
        let late = changed.load(Ordering::SeqCst) && request.contains("/delete_devices");
        late.then_some((403, json!({ "errcode": "M_FORBIDDEN", "error": "Not now" })))
    });

    let wrong = json!({ "old": "not this one", "new": "another horse battery 43", "sign_out_others": true });
    let wrong = phone
        .engine
        .dispatch("account.change_password", wrong)
        .await;
    assert_eq!(wrong.unwrap_err().code, "wrong_password");
    assert_eq!(laptop.run("app.state", json!({})).await["phase"], "ready");

    let args =
        json!({ "old": PASSWORD, "new": "another horse battery 43", "sign_out_others": true });
    let _ = phone.engine.dispatch("account.change_password", args).await;
    laptop.event("account.signed_out_by_server", |_| true).await;
}
