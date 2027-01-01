//! What a server gets out of the app if it can also forge: it knows the Ed25519 and Curve25519
//! private keys of whoever it wants to pass for, and nothing of their ML-DSA keys. In the end nothing
//! may have been sent to it, and nobody may look compared who isn't.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use matrix_sdk::{SqliteCryptoStore, ruma::canonical_json::CanonicalJsonValue};
use matrix_sdk_base::crypto::{
    olm::PrivateCrossSigningIdentity,
    store::CryptoStore,
    vodozemac::{
        Curve25519PublicKey, Ed25519PublicKey, Ed25519SecretKey, LabelledMessage, MlDsa65PublicKey,
        MlDsa65SecretKey, MlDsaRole, base64_encode, megolm,
        olm::{Account, HybridPreKey},
    },
};
use nacre_engine::vault::Vault;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::{Between, ByHand, Device, PASSWORD, chat, find, register, server};

const CERTIFICATE: &str = "io.github.orion2809.certificate";
const ONE_TIME_KEY: &str = "io.github.orion2809.signed_curve25519_mlkem1024";
const SIGNED_ONE_TIME_KEY: &str = "io.github.orion2809.signed_curve25519_mlkem1024_mldsa65";
const ML_DSA: &str = "io.github.orion2809.ml_dsa_65";
const OLM: &str = "io.github.orion2809.olm.v3.curve25519-mlkem-aes-sha2";
const NOTE: &str = "io.github.orion2809.checked.";

/// A server that changes its answers, and what it was sent.
pub(crate) struct Liar {
    pub(crate) address: String,
    lie: Arc<Mutex<Lie>>,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
    /// The answers to questions with this in their path come so much later.
    pub(crate) late: Arc<Mutex<Option<(&'static str, Duration)>>>,
}
/// Gets the path that was asked for, and the answer.
type Lie = Box<dyn FnMut(&str, &mut Value) + Send>;

impl Liar {
    pub(crate) async fn new(server: &str) -> Self {
        let server = server.strip_prefix("http://").unwrap().to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let liar = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            lie: Arc::new(Mutex::new(Box::new(|_, _| ()))),
            sent: Arc::default(),
            late: Arc::default(),
        };
        let (lie, sent, late) = (liar.lie.clone(), liar.sent.clone(), liar.late.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (server, lie, sent) = (server.clone(), lie.clone(), sent.clone());
                let late = *late.lock().unwrap();
                tokio::spawn(async move { Self::pass(stream, &server, &lie, &sent, late).await });
            }
        });
        liar
    }

    pub(crate) fn tell(&self, lie: impl FnMut(&str, &mut Value) + Send + 'static) {
        *self.lie.lock().unwrap() = Box::new(lie);
    }

    pub(crate) fn be_honest(&self) {
        self.tell(|_, _| ());
    }

    /// One request for each connection.
    async fn pass(
        mut stream: TcpStream,
        server: &str,
        lie: &Mutex<Lie>,
        sent: &Mutex<Vec<(String, Value)>>,
        late: Option<(&str, Duration)>,
    ) -> std::io::Result<()> {
        let (head, body) = read(&mut stream, true).await?;
        let mut lines: Vec<_> = head.trim_end().split("\r\n").collect();
        let path = lines[0].split(' ').nth(1).unwrap_or_default().to_owned();
        if let Ok(body) = serde_json::from_slice(&body) {
            sent.lock().unwrap().push((path.clone(), body));
        }
        // The older version of HTTP, so that the answer comes in one piece.
        let first = lines[0].replace("HTTP/1.1", "HTTP/1.0");
        lines[0] = &first;
        lines.retain(|line| {
            let line = line.to_lowercase();
            !line.starts_with("connection:") && !line.starts_with("accept-encoding:")
        });
        let mut to = TcpStream::connect(server).await?;
        to.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
            .await?;
        to.write_all(&body).await?;
        let (head, mut body) = read(&mut to, false).await?;
        if let Ok(mut answer) = serde_json::from_slice::<Value>(&body) {
            lie.lock().unwrap()(&path, &mut answer);
            body = answer.to_string().into_bytes();
        }
        if let Some((_, long)) = late.filter(|(part, _)| path.contains(part)) {
            tokio::time::sleep(long).await;
        }
        let head: Vec<_> = head
            .trim_end()
            .split("\r\n")
            .filter(|line| {
                let line = line.to_lowercase();
                !line.starts_with("content-length:") && !line.starts_with("connection:")
            })
            .collect();
        let head = format!(
            "{}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            head.join("\r\n"),
            body.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&body).await?;
        stream.shutdown().await
    }

    /// The devices that something encrypted was addressed to, as "user/device", since the last call.
    fn addressed(&self) -> BTreeSet<String> {
        let mut devices = BTreeSet::new();
        for (path, body) in &self.take(|path| path.contains("/sendToDevice/m.room.encrypted/")) {
            for (user, contents) in body["messages"].as_object().unwrap() {
                assert!(!path.is_empty());
                for (device, content) in contents.as_object().unwrap() {
                    assert_eq!(content["algorithm"], OLM);
                    devices.insert(format!("{user}/{device}"));
                }
            }
        }
        devices
    }

    /// How many messages were written in chats since the last call.
    fn messages(&self) -> usize {
        self.take(|path| path.contains("/send/m.room.encrypted/"))
            .len()
    }

    pub(crate) fn take(&self, which: impl Fn(&str) -> bool) -> Vec<(String, Value)> {
        let mut sent = self.sent.lock().unwrap();
        let (taken, left) = std::mem::take(&mut *sent)
            .into_iter()
            .partition(|(path, _)| which(path));
        *sent = left;
        taken
    }
}

/// The head of a request or an answer, and its body: as long as the head says, or up to the end.
async fn read(stream: &mut TcpStream, request: bool) -> std::io::Result<(String, Vec<u8>)> {
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|four| four == b"\r\n\r\n") {
            break end + 4;
        }
        if stream.read_buf(&mut bytes).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    };
    let head = String::from_utf8_lossy(&bytes[..end]).to_string();
    let length = head.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().unwrap())
    });
    let mut body = bytes.split_off(end);
    let length = length.or(request.then_some(0)).unwrap_or(usize::MAX);
    while body.len() < length && stream.read_buf(&mut body).await? > 0 {}
    Ok((head, body))
}

/// What the forger has worked out of someone's keys. The seeds that ML-DSA keys come from are here as
/// well, for the one test in each round that shows that only those are missing.
struct Victim {
    user: String,
    device: String,
    master: Ed25519SecretKey,
    self_signing: Ed25519SecretKey,
    account: Account,
}

impl Victim {
    async fn new(device: &Device, user: &str) -> Self {
        let dir = device._dir.path();
        // From a copy, since the app has its folder for itself.
        let copy = tempfile::tempdir().unwrap();
        std::fs::copy(dir.join("vault.json"), copy.path().join("vault.json")).unwrap();
        let key = Vault::new(copy.path(), device.secret.clone())
            .unwrap()
            .open(None)
            .unwrap();
        let store = SqliteCryptoStore::open_with_key(dir.join("store"), Some(&*key))
            .await
            .unwrap();
        let account = store.load_account().await.unwrap().unwrap();
        let name = account.device_id().to_string();
        let identity: PrivateCrossSigningIdentity = store.load_identity().await.unwrap().unwrap();
        let keys = identity.pickle().await.keys;
        let seed = |key: Value| serde_json::from_value(key["pickle"].clone()).unwrap();
        Self {
            user: user.to_owned(),
            device: name,
            master: seed(json!(keys.master_key)),
            self_signing: seed(json!(keys.self_signing_key)),
            account: Account::from_pickle(account.pickle().pickle),
        }
    }

    fn curve25519(&self) -> Curve25519PublicKey {
        self.account.curve25519_key()
    }

    /// The approval that Ed25519 can give to a device.
    fn approve(&self, device: &mut Value) {
        let signature = self.self_signing.sign(&canonical(device)).to_base64();
        let name = format!("ed25519:{}", self.self_signing.public_key().to_base64());
        device["signatures"][&self.user][name] = signature.into();
    }

    /// A new device of theirs, which they know nothing about.
    fn new_device(&self, name: &str) -> (Value, Account) {
        let account = Account::new();
        let mut device = json!({
            "user_id": self.user,
            "device_id": name,
            "algorithms": [OLM, "m.megolm.v1.aes-sha2"],
            "keys": {
                format!("curve25519:{name}"): account.curve25519_key().to_base64(),
                format!("ed25519:{name}"): account.ed25519_key().to_base64(),
            },
            "signatures": { &self.user: {} },
        });
        let signature = account.sign(canonical(&device)).to_base64();
        device["signatures"][&self.user][format!("ed25519:{name}")] = signature.into();
        self.approve(&mut device);
        (device, account)
    }

    /// A certificate with the right Ed25519 signatures, and ML-DSA signatures by these keys.
    fn certify(&self, device: &mut Value, forger: &Forger, device_key: &MlDsa65PublicKey) {
        let name = device["device_id"].as_str().unwrap().to_owned();
        let master = self.master.public_key();
        let self_signing = self.self_signing.public_key();
        let identity = LabelledMessage::new(
            "identity",
            &[
                self.user.as_bytes(),
                master.as_bytes(),
                forger.master.public_key().as_bytes(),
                self_signing.as_bytes(),
                forger.self_signing.public_key().as_bytes(),
            ],
        );
        let key = |kind: &str| device["keys"][format!("{kind}:{name}")].as_str().unwrap();
        let ed25519 = Ed25519PublicKey::from_base64(key("ed25519")).unwrap();
        let curve25519 = Curve25519PublicKey::from_base64(key("curve25519")).unwrap();
        let statement = LabelledMessage::new(
            "device that signs its keys",
            &[
                self.user.as_bytes(),
                name.as_bytes(),
                &identity.digest(),
                ed25519.as_bytes(),
                curve25519.as_bytes(),
                device_key.as_bytes(),
                &Sha256::digest(canonical(device)),
            ],
        );
        let sign = |ed25519: &Ed25519SecretKey, ml_dsa: &MlDsa65SecretKey, message| {
            let message: &LabelledMessage = message;
            [
                ed25519.sign(message.as_bytes()).to_bytes().to_vec(),
                ml_dsa.sign(message).unwrap().as_bytes().to_vec(),
            ]
            .concat()
        };
        let certificate = [
            vec![2],
            forger.master.public_key().as_bytes().to_vec(),
            forger.self_signing.public_key().as_bytes().to_vec(),
            sign(&self.master, &forger.master, &identity),
            device_key.as_bytes().to_vec(),
            sign(&self.self_signing, &forger.self_signing, &statement),
        ]
        .concat();
        assert_eq!(certificate.len(), 12_603);
        device["signatures"][&self.user][format!("{CERTIFICATE}:{name}")] =
            base64_encode(certificate).into();
    }

    /// The first message of a new Olm session from this device, with `fields` beside what it says.
    fn write(
        &self,
        to: &Victim,
        key: &HybridPreKey,
        kind: &str,
        content: Value,
        signer: Option<&MlDsa65SecretKey>,
    ) -> Value {
        let mut session = self
            .account
            .create_outbound_hybrid_session(to.curve25519(), key)
            .unwrap();
        let mut message = json!({
            "type": kind,
            "content": content,
            "sender": self.user,
            "sender_device": self.device,
            "keys": { "ed25519": self.account.ed25519_key().to_base64() },
            "recipient": to.user,
            "recipient_keys": { "ed25519": to.account.ed25519_key().to_base64() },
        });
        if let Some(signer) = signer {
            let mut fields: Vec<Vec<u8>> = Vec::new();
            for one in [self, to] {
                fields.extend([
                    one.user.clone().into_bytes(),
                    one.device.clone().into_bytes(),
                    one.account.ed25519_key().as_bytes().to_vec(),
                    one.curve25519().as_bytes().to_vec(),
                ]);
            }
            fields.push(session.session_id().into_bytes());
            let fields: Vec<_> = fields.iter().map(Vec::as_slice).collect();
            let signature = signer.sign(&LabelledMessage::new("session", &fields));
            message["io.github.orion2809.session_signature"] =
                signature.unwrap().to_base64().into();
        }
        let ciphertext = session.encrypt(message.to_string()).unwrap();
        json!({
            "algorithm": OLM,
            "sender_key": self.curve25519().to_base64(),
            "ciphertext": ciphertext,
        })
    }
}

/// ML-DSA keys that aren't the victim's.
struct Forger {
    master: MlDsa65SecretKey,
    self_signing: MlDsa65SecretKey,
    device: MlDsa65SecretKey,
}

impl Forger {
    fn new() -> Self {
        let key = |role| Ed25519SecretKey::new().ml_dsa_65(role);
        Self {
            master: key(MlDsaRole::Master),
            self_signing: key(MlDsaRole::SelfSigning),
            device: key(MlDsaRole::Device),
        }
    }

    /// With all of the victim's seeds, for comparison.
    fn with_seeds(victim: &Victim) -> Self {
        Self {
            master: victim.master.ml_dsa_65(MlDsaRole::Master),
            self_signing: victim.self_signing.ml_dsa_65(MlDsaRole::SelfSigning),
            device: victim.account.ml_dsa_65_key().unwrap(),
        }
    }
}

/// What Matrix signs of some JSON.
fn canonical(value: &Value) -> Vec<u8> {
    let mut value = value.clone();
    let object = value.as_object_mut().unwrap();
    object.remove("signatures");
    object.remove("unsigned");
    let value: CanonicalJsonValue = value.try_into().unwrap();
    value.to_string().into_bytes()
}

/// Change what the server says about someone's devices.
fn devices(
    user: &str,
    change: impl Fn(&mut serde_json::Map<String, Value>) + Send + 'static,
) -> impl Fn(&str, &mut Value) + Send + 'static {
    let user = user.to_owned();
    move |path, answer| {
        if path.contains("/keys/query")
            && let Some(devices) = answer["device_keys"].get_mut(&user)
        {
            change(devices.as_object_mut().unwrap());
        }
    }
}

fn certificate_of(device: &mut Value) -> &mut Value {
    let name = format!("{CERTIFICATE}:{}", device["device_id"].as_str().unwrap());
    let user = device["user_id"].as_str().unwrap().to_owned();
    &mut device["signatures"][user][name]
}

fn without_certificates(devices: &mut serde_json::Map<String, Value>) {
    for device in devices.values_mut() {
        let user = device["user_id"].as_str().unwrap().to_owned();
        device["signatures"][user]
            .as_object_mut()
            .unwrap()
            .retain(|name, _| !name.starts_with(CERTIFICATE));
    }
}

/// Someone whose server is this one.
async fn register_at(liar: &Liar, name: &str) -> (Device, String, String) {
    register(&liar.address, name).await
}

/// A command that must not work, and the reason that the app gives.
async fn refused(device: &Device, command: &str, args: Value) -> &'static str {
    let answer = Box::pin(device.engine.dispatch(command, args)).await;
    answer.expect_err(command).code
}

async fn contact(device: &Device, user: &str) -> Value {
    device.run("trust.contact", json!({ "user": user })).await
}

async fn has_certificate(server: &str, user: &str) {
    let asker = ByHand::new(server, user).await;
    for _ in 0..240 {
        let query = json!({ "device_keys": { user: [] } });
        let answer = asker.ask("POST", "keys/query", query).await;
        let mut devices = answer["device_keys"][user].as_object().unwrap().clone();
        if !devices.is_empty()
            && devices
                .values_mut()
                .all(|one| certificate_of(one).is_string())
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{user} has no certificate");
}

/// Two people compare pictures. Returns what each of them sees.
async fn pictures(alice: &mut Device, bob: &mut Device, bob_id: &str) -> [Value; 2] {
    alice.run("trust.verify", json!({ "user": bob_id })).await;
    let asked = bob
        .event("trust.verification", |e| e["step"] == "asked")
        .await;
    bob.run("trust.verify_accept", json!({ "flow": asked["flow"] }))
        .await;
    let compare = |e: &Value| e["step"] == "compare";
    let ours = alice.event("trust.verification", compare).await;
    let theirs = bob.event("trust.verification", compare).await;
    [ours, theirs]
}

async fn compare(alice: &mut Device, bob: &mut Device, bob_id: &str) {
    let [ours, theirs] = pictures(alice, bob, bob_id).await;
    assert_eq!(ours["emoji"], theirs["emoji"]);
    for (one, seen) in [(&mut *alice, ours), (&mut *bob, theirs)] {
        one.run("trust.verify_match", json!({ "flow": seen["flow"] }))
            .await;
    }
    for one in [alice, bob] {
        one.event("trust.verification", |e| e["step"] == "done")
            .await;
    }
}

/// Someone whom Alice never met.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_contact_needs_the_right_certificate() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _), (_carol, carol_id, _)) = tokio::join!(
        register_at(&liar, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    tokio::join!(
        has_certificate(&server, &bob_id),
        has_certificate(&server, &carol_id)
    );
    let asker = ByHand::new(&server, &bob_id).await;
    let query = json!({ "device_keys": { &carol_id: [] } });
    let mut carols = asker.ask("POST", "keys/query", query).await["device_keys"][&carol_id].take();
    let carols =
        certificate_of(carols.as_object_mut().unwrap().values_mut().next().unwrap()).take();
    let victim = Victim::new(&bob, &bob_id).await;
    let forger = Forger::new();
    liar.addressed();

    type Change = Box<dyn Fn(&mut Value) + Send>;
    let half = {
        let (victim, own, forger) = (
            Victim::new(&bob, &bob_id).await,
            Forger::with_seeds(&victim),
            Forger::new(),
        );
        // Bob's own ML-DSA keys are named, and someone else signs for them.
        move |device: &mut Value| {
            let mut other = device.clone();
            victim.certify(&mut other, &forger, forger.device.public_key());
            victim.certify(device, &own, own.device.public_key());
            let open = |value: &mut Value| {
                matrix_sdk_base::crypto::vodozemac::base64_decode(
                    certificate_of(value).as_str().unwrap(),
                )
                .unwrap()
            };
            let (mut right, wrong) = (open(device), open(&mut other));
            // The last 3,309 bytes are the ML-DSA signature for the device.
            let at = right.len() - 3_309;
            right[at..].copy_from_slice(&wrong[at..]);
            *certificate_of(device) = base64_encode(right).into();
        }
    };
    let lies: [(&str, Change); 5] = [
        (
            "none",
            Box::new(|device| {
                let mut one = serde_json::Map::from_iter([("it".to_owned(), device.take())]);
                without_certificates(&mut one);
                *device = one["it"].take();
            }),
        ),
        (
            "someone else’s",
            Box::new(move |device| *certificate_of(device) = carols.clone()),
        ),
        (
            "a changed one",
            Box::new(|device| {
                let text = certificate_of(device).as_str().unwrap().to_owned();
                let (start, end) = text.split_at(9_000);
                let other = if end.starts_with('A') { 'B' } else { 'A' };
                *certificate_of(device) = format!("{start}{other}{}", &end[1..]).into();
            }),
        ),
        (
            "nothing but its name",
            Box::new(|device| *certificate_of(device) = "".into()),
        ),
        ("one that Ed25519 alone vouches for", Box::new(half)),
    ];
    for (what, lie) in lies {
        liar.tell(devices(&bob_id, move |devices| {
            devices.values_mut().for_each(&lie);
        }));
        let start = json!({ "user": bob_id });
        assert_eq!(
            refused(&alice, "rooms.start_chat", start.clone()).await,
            "needs_update",
            "{what}"
        );
        let group = json!({ "name": "Crew", "people": [bob_id] });
        assert_eq!(
            refused(&alice, "rooms.start_group", group).await,
            "needs_update"
        );
        assert_eq!(refused(&alice, "trust.verify", start).await, "update_first");
        let seen = contact(&alice, &bob_id).await;
        assert_eq!(
            (&seen["keys"], &seen["verified"]),
            (&json!("needs_update"), &json!(false)),
            "{what}"
        );
        assert_eq!((liar.addressed().len(), liar.messages()), (0, 0), "{what}");
    }

    // The same tool with the right keys makes a certificate that counts. So it's the keys that count.
    let own = Forger::with_seeds(&victim);
    liar.tell(devices(&bob_id, move |devices| {
        for device in devices.values_mut() {
            victim.certify(device, &own, own.device.public_key());
        }
    }));
    assert_eq!(contact(&alice, &bob_id).await["keys"], Value::Null);
    drop(forger);

    liar.be_honest();
    let room = chat(&alice, &bob, &bob_id).await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "good to meet you" }),
        )
        .await;
    bob.sees(&room, "good to meet you").await;
}

/// Someone whom Alice knows, and whose pictures she compared.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_contact_stays_who_they_are() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    has_certificate(&server, &bob_id).await;
    let room = chat(&alice, &bob, &bob_id).await;
    compare(&mut alice, &mut bob, &bob_id).await;
    let is = async |keys: Value, verified: bool, changed: bool| {
        alice
            .until(
                &format!("{keys} {verified} {changed}"),
                "trust.contact",
                json!({ "user": bob_id }),
                |c| c["keys"] == keys && c["verified"] == verified && c["changed"] == changed,
            )
            .await;
    };
    is(Value::Null, true, false).await;
    let victim = Victim::new(&bob, &bob_id).await;
    let forger = Forger::new();
    let phone = format!("{bob_id}/{}", victim.device);
    let (silent, _) = victim.new_device("SILENT");
    let (mut forged, _) = victim.new_device("FORGED");
    victim.certify(&mut forged, &forger, forger.device.public_key());
    liar.addressed();

    // Bob's certificate is gone, and there are more devices. Nothing goes to anyone but his phone.
    let more = [silent.clone(), forged.clone()];
    let name = victim.device.clone();
    let other_key = Account::new().curve25519_key().to_base64();
    let swapped = {
        let bob = Victim::new(&bob, &bob_id).await;
        move |device: &mut Value| {
            // He signed another Curve25519 key with everything but ML-DSA.
            let user = bob.user.clone();
            device["keys"][format!("curve25519:{}", bob.device)] = other_key.clone().into();
            device["signatures"][&user] = json!({});
            let signature = bob.account.sign(canonical(device)).to_base64();
            device["signatures"][&user][format!("ed25519:{}", bob.device)] = signature.into();
            bob.approve(device);
        }
    };
    type Change = Box<dyn Fn(&mut serde_json::Map<String, Value>) + Send>;
    let lies: [(&str, Change); 3] = [
        ("no certificate", Box::new(without_certificates)),
        (
            "more devices",
            Box::new(move |devices| {
                for device in &more {
                    let name = device["device_id"].as_str().unwrap().to_owned();
                    devices.insert(name, device.clone());
                }
            }),
        ),
        (
            "another key",
            Box::new(move |devices| swapped(&mut devices[&name])),
        ),
    ];
    for (what, lie) in lies {
        liar.tell(devices(&bob_id, lie));
        is(Value::Null, true, false).await;
        // Whoever joins or leaves makes for a new key, and so does each new device that counts.
        alice
            .run("timeline.send", json!({ "room": room, "text": what }))
            .await;
        assert_eq!(bob.sees(&room, what).await["warning"], Value::Null);
        let addressed = liar.addressed();
        assert!(
            addressed.iter().all(|device| *device == phone),
            "{what}: {addressed:?}"
        );
        assert_eq!(liar.messages(), 1);
    }

    // A call sends something to every device that counts, each time.
    liar.tell(devices(&bob_id, {
        let more = [silent.clone(), forged.clone()];
        move |devices| {
            for device in &more {
                let name = device["device_id"].as_str().unwrap().to_owned();
                devices.insert(name, device.clone());
            }
        }
    }));
    is(Value::Null, true, false).await;
    if std::env::var("NACRE_CALL_SERVICE").is_ok() {
        alice
            .run("calls.join", json!({ "room": room, "video": false }))
            .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(liar.addressed(), BTreeSet::from([phone.clone()]));
        alice.run("calls.leave", json!({})).await;
    }

    // Only the device without a certificate, or only the one with a false one.
    let only = |device: &Value| {
        let device = device.clone();
        devices(&bob_id, move |devices| {
            devices.clear();
            let name = device["device_id"].as_str().unwrap().to_owned();
            devices.insert(name, device.clone());
        })
    };
    liar.addressed();
    liar.messages();
    let send = json!({ "room": room, "text": "for Bob alone" });
    for (device, keys, changed, reason) in [
        (&silent, json!("incomplete"), false, "keys_incomplete"),
        (&forged, Value::Null, true, "identity_changed"),
    ] {
        liar.tell(only(device));
        is(keys, false, changed).await;
        assert_eq!(refused(&alice, "timeline.send", send.clone()).await, reason);
        assert_eq!(
            refused(
                &alice,
                "calls.join",
                json!({ "room": room, "video": false })
            )
            .await,
            reason
        );
        let info = alice.run("rooms.info", json!({ "room": room })).await;
        let people = info["people"].as_array().unwrap();
        assert!(
            people
                .iter()
                .all(|one| one["verified"] == false || one["me"] == true)
        );
        assert_eq!((liar.addressed().len(), liar.messages()), (0, 0));
        let items = alice.run("timeline.open", json!({ "room": room })).await;
        assert!(find(items["items"].as_array().unwrap(), "for Bob alone").is_none());
    }

    // The server tells the truth again.
    liar.be_honest();
    is(Value::Null, true, false).await;
    alice.run("timeline.send", send).await;
    bob.sees(&room, "for Bob alone").await;
    assert_eq!(contact(&bob, &alice_id).await["verified"], true);
}

/// The keys that new conversations start with.
#[tokio::test(flavor = "multi_thread")]
async fn a_one_time_key_needs_both_signatures() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    has_certificate(&server, &bob_id).await;
    liar.tell(|path, answer| {
        if path.contains("/keys/claim") {
            answer["one_time_keys"] = json!({});
        }
    });
    let room = chat(&alice, &bob, &bob_id).await;
    let victim = Arc::new(Victim::new(&bob, &bob_id).await);
    let forger = Arc::new(Forger::new());
    let own = Arc::new(Forger::with_seeds(&victim));

    // The forger's own key, signed with Bob's Ed25519 key.
    let mut account = Account::new();
    account.generate_one_time_keys(1);
    let (id, pre_key) = account.hybrid_one_time_keys().into_iter().next().unwrap();
    let id = id.to_base64();
    let make = {
        let victim = victim.clone();
        move |signer: Option<&Forger>| {
            let mut key = json!({
                "key": pre_key.curve25519.to_base64(),
                "kem_key": pre_key.ml_kem.to_base64(),
            });
            let ed25519 = victim.account.sign(canonical(&key)).to_base64();
            key["signatures"][&victim.user][format!("ed25519:{}", victim.device)] = ed25519.into();
            if let Some(signer) = signer {
                let statement = LabelledMessage::new(
                    "one-time key",
                    &[
                        victim.user.as_bytes(),
                        victim.device.as_bytes(),
                        victim.account.ed25519_key().as_bytes(),
                        pre_key.curve25519.as_bytes(),
                        pre_key.ml_kem.as_bytes(),
                    ],
                );
                let signature = signer.device.sign(&statement).unwrap().to_base64();
                key["signatures"][&victim.user][format!("{ML_DSA}:{}", victim.device)] =
                    signature.into();
            }
            key
        }
    };
    let make = Arc::new(make);
    let give = {
        let (user, device) = (victim.user.clone(), victim.device.clone());
        move |algorithm: &'static str, key: Box<dyn Fn(&Value) -> Value + Send>| {
            let (user, device, id) = (user.clone(), device.clone(), id.clone());
            let claims = Arc::new(Mutex::new(0));
            let count = claims.clone();
            let lie = move |path: &str, answer: &mut Value| {
                if path.contains("/keys/claim") && answer["one_time_keys"][&user].is_object() {
                    *count.lock().unwrap() += 1;
                    let keys = answer["one_time_keys"][&user][&device].take();
                    let real = keys.as_object().unwrap().values().next().unwrap();
                    let name = format!("{algorithm}:{id}");
                    answer["one_time_keys"][&user][&device] = json!({ name: key(real) });
                }
            };
            (lie, claims)
        }
    };

    let send = json!({ "room": room, "text": "the key is under the mat" });
    let signed_by = |signer: Option<Arc<Forger>>| -> Box<dyn Fn(&Value) -> Value + Send> {
        let make = make.clone();
        Box::new(move |_: &Value| make(signer.as_deref()))
    };
    let real_signature: Box<dyn Fn(&Value) -> Value + Send> = {
        let (make, name) = (make.clone(), format!("{ML_DSA}:{}", victim.device));
        let user = victim.user.clone();
        Box::new(move |real| {
            let mut key = make(None);
            key["signatures"][&user][&name] = real["signatures"][&user][&name].clone();
            assert!(key["signatures"][&user][&name].is_string());
            key
        })
    };
    for (what, algorithm, key) in [
        ("Ed25519 alone", SIGNED_ONE_TIME_KEY, signed_by(None)),
        ("the older name", ONE_TIME_KEY, signed_by(None)),
        (
            "another ML-DSA key",
            SIGNED_ONE_TIME_KEY,
            signed_by(Some(forger.clone())),
        ),
        (
            "the signature of another key",
            SIGNED_ONE_TIME_KEY,
            real_signature,
        ),
    ] {
        let (lie, claims) = give(algorithm, key);
        liar.tell(lie);
        assert_eq!(
            refused(&alice, "timeline.send", send.clone()).await,
            "no_keys",
            "{what}"
        );
        assert!(*claims.lock().unwrap() > 0, "{what}: nobody asked");
        assert_eq!((liar.addressed().len(), liar.messages()), (0, 0), "{what}");
    }

    // An honest key, and the message goes to Bob.
    liar.be_honest();
    alice.run("timeline.send", send.clone()).await;
    bob.sees(&room, "the key is under the mat").await;
    let phone = BTreeSet::from([format!("{bob_id}/{}", victim.device)]);
    assert_eq!(liar.addressed(), phone);

    // The same tool with the right ML-DSA key: someone new sends to the forger. So the lies above
    // weren't refused for another reason.
    let other = Liar::new(&server).await;
    let (dora, _, _) = register_at(&other, "dora").await;
    let (lie, _) = give(SIGNED_ONE_TIME_KEY, signed_by(Some(own)));
    other.tell(lie);
    let room = chat(&dora, &bob, &bob_id).await;
    dora.run("timeline.send", json!({ "room": room, "text": "hello" }))
        .await;
    for _ in 0..40 {
        if other.messages() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(other.addressed(), phone);
}

/// Somebody who is asked into a group gets its keys from then on. If they say no, these don't stay in their backup for good.
#[tokio::test(flavor = "multi_thread")]
async fn keys_of_an_invitation_that_was_turned_down_dont_stay() {
    let Some(server) = server() else { return };
    // In place of half a day and of a month. SAFETY: the tests run one after the other.
    unsafe {
        std::env::set_var("NACRE_SPARE_KEYS", "3000");
        std::env::set_var("NACRE_UNKNOWN_KEYS", "9000");
    }
    let (bob, bob_id, _) = register(&server, "bob").await;
    unsafe { std::env::remove_var("NACRE_SPARE_KEYS") };
    let (alice, alice_id, _) = register(&server, "alice").await;
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let group = json!({ "name": "Choir", "people": [bob_id] });
    let room = alice.run("rooms.start_group", group).await["room"].clone();
    let room = room.as_str().unwrap().to_owned();
    bob.until("the invitation", "rooms.list", json!({}), |list| {
        let rooms = list["rooms"].as_array().unwrap();
        rooms
            .iter()
            .any(|one| one["id"] == *room && one["invited"] == true)
    })
    .await;
    alice
        .run(
            "timeline.send",
            json!({ "room": room, "text": "Who sings?" }),
        )
        .await;
    let hers = ByHand::new(&server, &bob_id).await;
    let comes_to = async |wanted: bool| {
        for _ in 0..80 {
            let version = hers.ask("GET", "room_keys/version", Value::Null).await;
            let version = version["version"].as_str().unwrap();
            let path = format!("room_keys/keys?version={version}");
            let all = hers.ask("GET", &path, Value::Null).await;
            let keys = all["rooms"][&room]["sessions"].as_object();
            if keys.is_some_and(|keys| !keys.is_empty()) == wanted {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    };
    assert!(comes_to(true).await, "the backup has it while he's asked");
    bob.run("rooms.leave", json!({ "room": room })).await;
    let goes = comes_to(false).await;
    unsafe { std::env::remove_var("NACRE_UNKNOWN_KEYS") };
    assert!(goes, "and then it goes");
}

/// Whoever shares a chat with somebody can send them keys of chats that there never were. They would stay for good, here
/// and in the backup.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_of_a_chat_that_never_was_doesnt_stay() {
    let Some(server) = server() else { return };
    // In place of half a day and of a month. SAFETY: the tests run one after the other.
    unsafe {
        std::env::set_var("NACRE_SPARE_KEYS", "3000");
        std::env::set_var("NACRE_UNKNOWN_KEYS", "9000");
    }
    let (alice, alice_id, _) = register(&server, "alice").await;
    unsafe { std::env::remove_var("NACRE_SPARE_KEYS") };
    let (bob, bob_id, _) = register(&server, "bob").await;
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let (from, to) = tokio::join!(Victim::new(&bob, &bob_id), Victim::new(&alice, &alice_id));
    let (hand, hers) = tokio::join!(
        ByHand::new(&server, &bob_id),
        ByHand::new(&server, &alice_id)
    );
    let own = Forger::with_seeds(&from);
    let claim = json!({ "one_time_keys": { &alice_id: { &to.device: SIGNED_ONE_TIME_KEY } } });
    let answer = hand.ask("POST", "keys/claim", claim).await;
    let keys = answer["one_time_keys"][&alice_id][&to.device].as_object();
    let key = keys.unwrap().values().next().unwrap();
    let curve25519 = Curve25519PublicKey::from_base64(key["key"].as_str().unwrap()).unwrap();
    let pre_key: HybridPreKey = serde_json::from_value(json!({
        "curve25519": curve25519, "ml_kem": key["kem_key"],
    }))
    .unwrap();
    let nowhere = "!nowhere:localhost";
    let group = megolm::GroupSession::new(Default::default());
    let room_key = json!({
        "algorithm": "m.megolm.v1.aes-sha2", "room_id": nowhere,
        "session_id": group.session_id(), "session_key": group.session_key().to_base64(),
    });
    let message = from.write(&to, &pre_key, "m.room_key", room_key, Some(&own.device));
    let message = json!({ "messages": { &alice_id: { &to.device: message } } });
    hand.ask("PUT", "sendToDevice/m.room.encrypted/nowhere", message)
        .await;

    let comes_to = async |wanted: bool| {
        for _ in 0..80 {
            let version = hers.ask("GET", "room_keys/version", Value::Null).await;
            let version = version["version"].as_str().unwrap();
            let path = format!("room_keys/keys?version={version}");
            let all = hers.ask("GET", &path, Value::Null).await;
            if all["rooms"][nowhere].is_null() != wanted {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    };
    assert!(
        comes_to(true).await,
        "first it waits for the chat, in the backup too"
    );
    assert!(comes_to(false).await, "and then it goes");
    unsafe { std::env::remove_var("NACRE_UNKNOWN_KEYS") };
    // What belongs to a chat stays.
    bob.run(
        "timeline.send",
        json!({ "room": room, "text": "still here" }),
    )
    .await;
    alice.sees(&room, "still here").await;
}

/// Speaking as someone takes more than their X25519 key.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_needs_the_signature_of_its_device() {
    let Some(server) = server() else { return };
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let room = chat(&alice, &bob, &bob_id).await;
    bob.run("timeline.send", json!({ "room": room, "text": "it’s me" }))
        .await;
    alice.sees(&room, "it’s me").await;
    let (from, to) = tokio::join!(Victim::new(&bob, &bob_id), Victim::new(&alice, &alice_id));
    let hand = ByHand::new(&server, &bob_id).await;
    let forger = Forger::new();
    let own = Forger::with_seeds(&from);

    let mut seen = BTreeMap::new();
    for (what, signer) in [
        ("no signature", None),
        ("another’s signature", Some(&forger)),
        ("Bob’s signature", Some(&own)),
    ] {
        let claim = json!({ "one_time_keys": { &alice_id: { &to.device: SIGNED_ONE_TIME_KEY } } });
        let answer = hand.ask("POST", "keys/claim", claim).await;
        let key = answer["one_time_keys"][&alice_id][&to.device]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        let pre_key: HybridPreKey = serde_json::from_value(json!({
            "curve25519": serde_json::from_value::<Curve25519PublicKey>(json!(
                Curve25519PublicKey::from_base64(key["key"].as_str().unwrap()).unwrap()
            )).unwrap(),
            "ml_kem": key["kem_key"],
        }))
        .unwrap();

        let mut group = megolm::GroupSession::new(Default::default());
        let session_id = group.session_id();
        let room_key = json!({
            "algorithm": "m.megolm.v1.aes-sha2", "room_id": room,
            "session_id": session_id, "session_key": group.session_key().to_base64(),
        });
        let signer = signer.map(|signer| &signer.device);
        let message = from.write(&to, &pre_key, "m.room_key", room_key, signer);
        let id = u32::from_be_bytes(super::random_secret()[..4].try_into().unwrap());
        hand.ask(
            "PUT",
            &format!("sendToDevice/m.room.encrypted/{id}"),
            json!({ "messages": { &alice_id: { &to.device: message } } }),
        )
        .await;
        let words = json!({
            "type": "m.room.message", "room_id": room,
            "content": { "msgtype": "m.text", "body": format!("Bob says: {what}") },
        });
        let event = hand
            .send(
                &room,
                "m.room.encrypted",
                json!({
                    "algorithm": "m.megolm.v1.aes-sha2", "session_id": session_id,
                    "ciphertext": group.encrypt(words.to_string()).to_base64(),
                    "sender_key": from.curve25519().to_base64(), "device_id": from.device,
                }),
            )
            .await;
        seen.insert(what, event);
    }

    // The right one is there, and the two before it have had their time.
    let words = "Bob says: Bob’s signature";
    assert_eq!(alice.sees(&room, words).await["warning"], Value::Null);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let items = alice.run("timeline.open", json!({ "room": room })).await;
    for what in ["no signature", "another’s signature"] {
        let item = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["event"] == seen[what])
            .unwrap_or_else(|| panic!("{what}: no message"));
        assert_eq!(item["kind"], "undecryptable", "{what}");
        assert_eq!(item["text"], Value::Null, "{what}");
    }
}

/// The server shows Bob with ML-DSA keys of its own. His Ed25519 keys, and so the pictures of
/// ordinary Matrix, are the right ones.
#[tokio::test(flavor = "multi_thread")]
async fn pictures_differ_as_soon_as_a_key_does() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let victim = Victim::new(&bob, &bob_id).await;
    let forger = Forger::new();
    liar.tell(devices(&bob_id, move |devices| {
        for device in devices.values_mut() {
            victim.certify(device, &forger, forger.device.public_key());
        }
    }));
    // Nobody can tell at the first meeting. That's what the pictures are for.
    chat(&alice, &bob, &bob_id).await;
    let [ours, theirs] = pictures(&mut alice, &mut bob, &bob_id).await;
    assert_eq!(ours["emoji"].as_array().unwrap().len(), 7);
    assert_ne!(ours["emoji"], theirs["emoji"]);
    assert_ne!(ours["numbers"], theirs["numbers"]);

    alice
        .run("trust.verify_mismatch", json!({ "flow": ours["flow"] }))
        .await;
    let end = bob
        .event("trust.verification", |e| e["step"] == "cancelled")
        .await;
    assert_eq!(end["update"], false);
    for (one, other) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let seen = contact(one, other).await;
        assert_eq!(
            (&seen["verified"], &seen["different"]),
            (&json!(false), &json!(true))
        );
    }

    // The real keys are another identity.
    liar.be_honest();
    alice
        .until(
            "the change",
            "trust.contact",
            json!({ "user": bob_id }),
            |c| c["changed"] == true && c["verified"] == false,
        )
        .await;
}

/// Who was verified once doesn't count as that any more after the pictures were different, until they're the same again.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_stays_verified_whose_pictures_were_different() {
    let Some(server) = server() else { return };
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    chat(&alice, &bob, &bob_id).await;
    for is_same in [true, false, true] {
        let [ours, theirs] = pictures(&mut alice, &mut bob, &bob_id).await;
        let what = if is_same {
            "trust.verify_match"
        } else {
            "trust.verify_mismatch"
        };
        alice.run(what, json!({ "flow": ours["flow"] })).await;
        if is_same {
            bob.run(what, json!({ "flow": theirs["flow"] })).await;
        }
        for (one, other) in [(&alice, &bob_id), (&bob, &alice_id)] {
            let fits = |seen: &Value| seen["verified"] == is_same && seen["different"] == !is_same;
            one.until("it", "trust.contact", json!({ "user": other }), fits)
                .await;
        }
    }
}

/// The pictures are the same, but the server keeps to itself what Alice signs after that. Then her app
/// doesn't say that it worked.
#[tokio::test(flavor = "multi_thread")]
async fn a_comparison_that_left_nothing_isnt_done() {
    let Some(server) = server() else { return };
    let line = Between::new(&server).await;
    let ((mut alice, alice_id, _), (mut bob, bob_id, _)) =
        tokio::join!(register(&line.address, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    chat(&alice, &bob, &bob_id).await;
    line.set(|request| {
        let is_it = request.contains("/keys/signatures/upload");
        is_it.then(|| (200, json!({ "failures": {} })))
    });
    let [ours, theirs] = pictures(&mut alice, &mut bob, &bob_id).await;
    for (one, seen) in [(&alice, &ours), (&bob, &theirs)] {
        let same = json!({ "flow": seen["flow"] });
        one.run("trust.verify_match", same).await;
    }
    let is_over = |e: &Value| ["done", "unsigned"].contains(&e["step"].as_str().unwrap());
    let end = alice.event("trust.verification", is_over).await;
    assert_eq!(end["step"], "unsigned");
    assert_eq!(contact(&alice, &bob_id).await["verified"], false);
}

/// Someone starts over. Their new certificate comes a moment after their new identity, and that isn't
/// another change. Other ML-DSA keys are.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_identity_is_told_once() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    has_certificate(&server, &bob_id).await;
    let room = chat(&alice, &bob, &bob_id).await;
    liar.tell(devices(&bob_id, without_certificates));
    bob.run("trust.start_over", json!({ "password": PASSWORD }))
        .await;
    has_certificate(&server, &bob_id).await;

    let seen = async |what: &str, fits: &dyn Fn(&Value) -> bool| {
        let args = json!({ "room": room });
        let list = alice
            .until(what, "trust.changed", args, |list| fits(&list["people"][0]))
            .await;
        list["people"][0].clone()
    };
    let first = seen("the change", &|one| one["identity"].is_string()).await;
    assert_eq!(first["again"], false);
    let other = |one: &Value| one["identity"].is_string() && one["identity"] != first["identity"];
    liar.be_honest();
    contact(&alice, &bob_id).await;
    let second = seen("the certificate", &other).await;
    assert_eq!(second["again"], false);

    let (victim, forger) = (Victim::new(&bob, &bob_id).await, Forger::new());
    liar.tell(devices(&bob_id, move |devices| {
        for device in devices.values_mut() {
            victim.certify(device, &forger, forger.device.public_key());
        }
    }));
    contact(&alice, &bob_id).await;
    let third = seen("other keys", &|one| {
        other(one) && one["identity"] != second["identity"]
    })
    .await;
    assert_eq!(third["again"], true);
    // Accepting is for what was shown.
    let old = json!({ "user": bob_id, "identity": second["identity"] });
    assert_eq!(
        refused(&alice, "trust.accept_identity", old).await,
        "changed_again"
    );
}

/// Nobody knows yet whether a new identity is really that person, so what it writes stays closed. A
/// server could show another one for a moment otherwise, and its words would go on standing there.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_new_identity_writes_waits_until_it_was_accepted() {
    let Some(server) = server() else { return };
    let ((alice, _, _), (bob, bob_id, _)) =
        tokio::join!(register(&server, "alice"), register(&server, "bob"));
    has_certificate(&server, &bob_id).await;
    let room = chat(&alice, &bob, &bob_id).await;
    // A key that he gave out before is still from him, so he hasn't written yet.
    let write = async |who: &Device, text: &str| {
        let message = json!({ "room": room, "text": text });
        who.run("timeline.send", message).await;
    };
    write(&alice, "before").await;
    bob.sees(&room, "before").await;

    let password = json!({ "password": PASSWORD });
    bob.run("trust.start_over", password).await;
    has_certificate(&server, &bob_id).await;
    let here = json!({ "room": room });
    let shown = alice
        .until("the change", "trust.changed", here.clone(), |list| {
            list["people"][0]["identity"].is_string()
        })
        .await;
    write(&bob, "after").await;
    let closed = |list: &Value| {
        let items = list["items"].as_array().unwrap();
        items
            .iter()
            .any(|one| one["kind"] == "undecryptable" && one["other_identity"] == true)
    };
    let list = alice
        .until("a closed message", "timeline.open", here.clone(), closed)
        .await;
    let items = list["items"].as_array().unwrap();
    assert!(find(items, "after").is_none());

    let accept = json!({ "user": bob_id, "identity": shown["people"][0]["identity"] });
    alice.run("trust.accept_identity", accept).await;
    assert_eq!(alice.sees(&room, "after").await["warning"], Value::Null);
    let list = alice.run("timeline.open", here).await;
    assert!(!closed(&list));
}

/// Whoever breaks Ed25519 also puts another key for comparing under the user's own master key. That
/// must not make this device take over what the server says of the user's ML-DSA keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_forged_key_beside_it_changes_nothing_about_ones_own_identity() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let victim = Victim::new(&alice, &alice_id).await;
    let forger = Forger::new();
    let (mut forged, _) = victim.new_device("FORGED");
    victim.certify(&mut forged, &forger, forger.device.public_key());
    let other = Ed25519SecretKey::new().public_key().to_base64();
    let mut comparing = json!({
        "user_id": alice_id,
        "usage": ["user_signing"],
        "keys": { format!("ed25519:{other}"): other },
    });
    let signature = victim.master.sign(&canonical(&comparing)).to_base64();
    let master = format!("ed25519:{}", victim.master.public_key().to_base64());
    comparing["signatures"] = json!({ &alice_id: { master: signature } });
    liar.addressed();
    // Only the forged one shows a certificate, so there's nothing else to go by.
    let own = devices(&alice_id, move |devices| {
        without_certificates(devices);
        devices.insert("FORGED".into(), forged.clone());
    });
    let user = alice_id.clone();
    liar.tell(move |path, answer| {
        own(path, answer);
        if let Some(keys) = answer["user_signing_keys"].get_mut(&user) {
            *keys = comparing.clone();
        }
        if path.ends_with("/devices") {
            let all = answer["devices"].as_array_mut().unwrap();
            all.push(json!({ "device_id": "FORGED", "display_name": "Alice’s laptop" }));
        }
    });
    alice.run("trust.look_again", json!({})).await;
    alice
        .until("the forged one", "trust.devices", json!({}), |list| {
            let list = list["devices"].as_array().unwrap();
            list.len() == 3 && list.iter().all(|one| one["approved"] == one["this"])
        })
        .await;
    for number in 0..3 {
        let text = format!("just us {number}");
        let message = json!({ "room": room, "text": text });
        alice.run("timeline.send", message).await;
        bob.sees(&room, &text).await;
        alice.run("trust.look_again", json!({})).await;
    }
    let addressed = liar.addressed();
    assert!(!addressed.is_empty());
    assert!(
        addressed.iter().all(|device| device.starts_with(&bob_id)),
        "{addressed:?}"
    );
}

/// What the user's other devices know about whom they compared.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_right_note_nobody_is_compared() {
    let Some(server) = server() else { return };
    let ((mut alice, alice_id, recovery), (mut bob, bob_id, _), (carol, carol_id, _)) = tokio::join!(
        register(&server, "alice"),
        register(&server, "bob"),
        register(&server, "carol")
    );
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id),
        has_certificate(&server, &carol_id)
    );
    chat(&alice, &bob, &bob_id).await;
    chat(&alice, &carol, &carol_id).await;
    compare(&mut alice, &mut bob, &bob_id).await;
    alice
        .until(
            "verified",
            "trust.contact",
            json!({ "user": bob_id }),
            |c| c["verified"] == true,
        )
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let lies: [(&str, Lie); 4] = [
        (
            "held back",
            Box::new(|_, answer| each_note(answer, &|_| None)),
        ),
        (
            "swapped",
            Box::new(|_, answer| {
                let mut notes = Vec::new();
                collect_notes(answer, &mut notes);
                let contents: Vec<_> = notes.iter().map(|note| note["content"].clone()).collect();
                each_note(answer, &|note| {
                    let mut note = note.clone();
                    let at = contents.iter().position(|one| *one == note["content"]);
                    let other = (at.unwrap() + 1) % contents.len();
                    note["content"] = contents[other].clone();
                    // One that comes alone can't be swapped, so it doesn't come.
                    (contents.len() > 1).then_some(note)
                });
            }),
        ),
        (
            "damaged",
            Box::new(|_, answer| {
                each_note(answer, &|note| {
                    let mut note = note.clone();
                    let text = note["content"]["ciphertext"].as_str()?.to_owned();
                    let first = if text.starts_with('A') { "B" } else { "A" };
                    note["content"]["ciphertext"] = format!("{first}{}", &text[1..]).into();
                    Some(note)
                });
            }),
        ),
        ("as it is", Box::new(|_, _| ())),
    ];
    for (what, mut lie) in lies {
        let liar = Liar::new(&server).await;
        // The phone would say it itself. This is about the notes alone.
        liar.tell(move |path, answer| {
            lie(path, answer);
            if let Some(said) = answer.pointer_mut("/extensions/to_device/events") {
                *said = json!([]);
            }
        });
        let laptop = Device::new().await;
        laptop
            .run(
                "account.login",
                json!({ "server": liar.address, "username": alice_id, "password": PASSWORD }),
            )
            .await;
        laptop
            .run("trust.unlock_recovery", json!({ "recovery_key": recovery }))
            .await;
        let verified = async |user: &str| contact(&laptop, user).await["verified"] == true;
        if what == "as it is" {
            laptop
                .until(
                    "verified",
                    "trust.contact",
                    json!({ "user": bob_id }),
                    |c| c["verified"] == true,
                )
                .await;
        } else {
            for _ in 0..16 {
                assert!(!verified(&bob_id).await, "{what}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        assert!(!verified(&carol_id).await, "{what}");
        // The phone doesn't forget it, whatever the laptop said meanwhile.
        assert_eq!(contact(&alice, &bob_id).await["verified"], true, "{what}");
    }
}

fn collect_notes(value: &Value, notes: &mut Vec<Value>) {
    match value {
        Value::Object(fields) => {
            if is_note(value) {
                notes.push(value.clone());
            }
            fields.values().for_each(|one| collect_notes(one, notes));
        }
        Value::Array(items) => items.iter().for_each(|one| collect_notes(one, notes)),
        _ => (),
    }
}

fn is_note(value: &Value) -> bool {
    value["type"]
        .as_str()
        .is_some_and(|kind| kind.starts_with(NOTE))
}

/// Changes each note in an answer, or takes it out.
pub(crate) fn each_note(value: &mut Value, change: &dyn Fn(&Value) -> Option<Value>) {
    match value {
        Value::Object(fields) => fields.values_mut().for_each(|one| each_note(one, change)),
        Value::Array(items) => {
            let all = std::mem::take(items).into_iter();
            *items = all
                .filter_map(|one| {
                    if is_note(&one) {
                        change(&one)
                    } else {
                        Some(one)
                    }
                })
                .collect();
            items.iter_mut().for_each(|one| each_note(one, change));
        }
        _ => (),
    }
}

/// A new device in the user's own account would get everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_of_ones_own_needs_a_certificate_too() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    let ((alice, alice_id, _), (bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    tokio::join!(
        has_certificate(&server, &alice_id),
        has_certificate(&server, &bob_id)
    );
    let room = chat(&alice, &bob, &bob_id).await;
    let victim = Victim::new(&alice, &alice_id).await;
    let forger = Forger::new();
    let (silent, _) = victim.new_device("SILENT");
    let (mut forged, _) = victim.new_device("FORGED");
    victim.certify(&mut forged, &forger, forger.device.public_key());
    liar.addressed();
    let own = devices(&alice_id, move |devices| {
        devices.insert("SILENT".into(), silent.clone());
        devices.insert("FORGED".into(), forged.clone());
    });
    liar.tell(move |path, answer| {
        own(path, answer);
        if path.ends_with("/devices") {
            let all = answer["devices"].as_array_mut().unwrap();
            for name in ["SILENT", "FORGED"] {
                all.push(json!({ "device_id": name, "display_name": "Alice’s laptop" }));
            }
        }
    });
    alice.run("trust.look_again", json!({})).await;

    let list = alice.run("trust.devices", json!({})).await;
    let list = list["devices"].as_array().unwrap();
    assert!(list.len() >= 3);
    for device in list {
        let real = device["this"] == true;
        assert_eq!(
            (&device["approved"], &device["certificate"]),
            (&json!(real), &json!(real)),
            "{device}"
        );
    }
    let protection = alice.run("trust.protection", json!({})).await;
    assert_eq!(protection["device_approved"], true);

    // Room keys, and the key of a new backup.
    alice
        .run("timeline.send", json!({ "room": room, "text": "just us" }))
        .await;
    bob.sees(&room, "just us").await;
    alice
        .run("account.prove", json!({ "password": PASSWORD }))
        .await;
    alice.run("trust.create_recovery", json!({})).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let addressed = liar.addressed();
    assert!(!addressed.is_empty());
    assert!(
        addressed.iter().all(|device| device.starts_with(&bob_id)),
        "{addressed:?}"
    );
}

/// Others would need this device's certificate, and the server doesn't show it.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_says_so_if_its_certificate_is_held_back() {
    let Some(server) = server() else { return };
    let liar = Liar::new(&server).await;
    // It drops what it's sent, and says that all is well.
    liar.tell(|path, answer| {
        if path.contains("/keys/query") {
            for devices in answer["device_keys"].as_object_mut().unwrap().values_mut() {
                without_certificates(devices.as_object_mut().unwrap());
            }
        }
    });
    let ((mut alice, alice_id, _), (_bob, bob_id, _)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    // The app looks after each sync. Without news the next one takes half a minute.
    let hand = ByHand::new(&server, &bob_id).await;
    let news = tokio::spawn(async move {
        for id in 0.. {
            let path = format!("sendToDevice/m.dummy/{id}");
            let messages = json!({ "messages": { &alice_id: { "*": {} } } });
            hand.ask("PUT", &path, messages).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    alice
        .event("app.state", |state| {
            state["protection"]["certificate_shown"] == false
        })
        .await;
    let mut uploads = liar.take(|path| path.contains("/keys/upload"));
    uploads.retain(|(_, body)| body.to_string().contains(CERTIFICATE));
    assert!((3..=20).contains(&uploads.len()), "{}", uploads.len());
    // That's about what others see. The device itself is as good as before.
    let protection = alice.run("trust.protection", json!({})).await;
    assert_eq!(
        (
            &protection["certificate_shown"],
            &protection["device_approved"]
        ),
        (&json!(false), &json!(true))
    );

    liar.be_honest();
    alice.run("trust.look_again", json!({})).await;
    alice
        .until("the certificate", "trust.protection", json!({}), |now| {
            now["certificate_shown"] == true
        })
        .await;
    news.abort();
}

/// Bob takes part in the call from a device that Alice hasn't seen yet. When she asks about it, the server shows
/// somebody else in his place, who approved it. That device gets no key of hers.
#[tokio::test(flavor = "multi_thread")]
async fn no_call_key_goes_to_whoever_the_server_shows_in_the_middle_of_a_call() {
    let Some(server) = server() else { return };
    if std::env::var("NACRE_CALL_SERVICE").is_err() {
        eprintln!("NACRE_CALL_SERVICE isn't set, so this test is skipped");
        return;
    }
    let liar = Liar::new(&server).await;
    let ((alice, _, _), (bob, bob_id, recovery)) =
        tokio::join!(register_at(&liar, "alice"), register(&server, "bob"));
    has_certificate(&server, &bob_id).await;
    let room = chat(&alice, &bob, &bob_id).await;
    let join = json!({ "room": room });
    let there = async |how_many: usize| {
        alice
            .until("the others", "calls.members", join.clone(), |call| {
                call["members"].as_array().unwrap().len() == how_many
            })
            .await
    };
    alice.run("calls.join", join.clone()).await;
    bob.run("calls.join", join.clone()).await;
    there(2).await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    let (victim, forger) = (Victim::new(&bob, &bob_id).await, Forger::new());
    let forge = devices(&bob_id, move |devices| {
        for device in devices.values_mut() {
            victim.certify(device, &forger, forger.device.public_key());
        }
    });
    // Nor does it say that his devices changed.
    liar.tell(move |path, answer| {
        if path.contains("/sync") {
            answer["extensions"]["e2ee"]["device_lists"] = json!({});
        }
        forge(path, answer);
    });
    let laptop = Device::new().await;
    let sign_in = json!({ "server": server, "username": bob_id, "password": PASSWORD });
    laptop.run("account.login", sign_in).await;
    let unlock = json!({ "recovery_key": recovery });
    laptop.run("trust.unlock_recovery", unlock).await;
    let state = laptop.run("app.state", json!({})).await;
    let name = format!("{bob_id}/{}", state["device_id"].as_str().unwrap());
    liar.addressed();
    laptop.run("calls.join", join.clone()).await;
    there(3).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let asked = liar.take(|path| path.contains("/keys/query"));
    assert!(!asked.is_empty(), "she never asked who that is");
    let got = liar.addressed();
    assert!(!got.contains(&name), "{name} got something: {got:?}");
}
