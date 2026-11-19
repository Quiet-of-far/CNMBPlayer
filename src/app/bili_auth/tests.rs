use super::super::bili::BiliClient;
use super::*;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};

fn session(uid: u64) -> BiliSession {
    BiliSession {
        cookies: BTreeMap::from([
            ("SESSDATA".into(), "synthetic-secret".into()),
            ("bili_jct".into(), "synthetic-csrf".into()),
            ("DedeUserID".into(), uid.to_string()),
        ]),
        nickname: format!("Test {uid}"),
        uid,
    }
}
struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cnmplayer-bili-auth-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn file(&self) -> std::path::PathBuf {
        self.0.join("session.toml")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cancelled_and_superseded_login_cannot_write_or_restore_credentials() {
    let tmp = Temp::new();
    let store = AuthStore::default();
    let old = store.begin_operation();
    let new = store.begin_operation();
    assert!(!store.commit(tmp.file(), session(1), old).unwrap());
    assert!(!tmp.file().exists());
    assert!(store.commit(tmp.file(), session(2), new).unwrap());
    let bytes = std::fs::read(tmp.file()).unwrap();
    assert!(!store.commit(tmp.file(), session(1), old).unwrap());
    assert_eq!(std::fs::read(tmp.file()).unwrap(), bytes);
    assert_eq!(store.snapshot().1.unwrap().uid, 2);
    let logout = store.begin_operation();
    assert!(store.logout(tmp.file(), logout).unwrap());
    assert!(!store.commit(tmp.file(), session(2), new).unwrap());
    assert!(store.snapshot().1.is_none());
    assert!(!tmp.file().exists());
}
#[test]
fn stale_expiry_and_cleanup_cannot_clear_a_new_account() {
    let tmp = Temp::new();
    let store = AuthStore::default();
    assert!(
        store
            .commit(tmp.file(), session(1), store.begin_operation())
            .unwrap()
    );
    let old = store.snapshot().0;
    assert!(store.expire(old));
    let expired = store.take_expired().unwrap();
    assert!(store.take_expired().is_none());
    assert!(
        store
            .commit(tmp.file(), session(2), store.begin_operation())
            .unwrap()
    );
    assert!(!store.expire(old));
    store.clear_expired(tmp.file(), expired).unwrap();
    assert_eq!(store.snapshot().1.unwrap().uid, 2);
    assert!(tmp.file().exists());
}
#[test]
fn save_and_logout_failures_preserve_active_identity() {
    let tmp = Temp::new();
    let store = AuthStore::default();
    store.restore(session(1));
    assert!(
        store
            .commit(tmp.0.clone(), session(2), store.begin_operation())
            .is_err()
    );
    assert_eq!(store.snapshot().1.unwrap().uid, 1);
    assert!(
        store
            .logout(tmp.0.clone(), store.begin_operation())
            .is_err()
    );
    assert_eq!(store.snapshot().1.unwrap().uid, 1);
    let mut invalid = session(2);
    invalid.cookies.remove("bili_jct");
    assert!(
        store
            .commit(tmp.file(), invalid, store.begin_operation())
            .is_err()
    );
    assert!(!tmp.file().exists());
}
#[test]
fn poll_states_and_incomplete_confirmation_are_distinct() {
    for (code, expected) in [
        (86101, "waiting"),
        (86090, "scanned"),
        (86038, "expired"),
        (0, "confirmed"),
    ] {
        let state = parse_poll(
            &serde_json::json!({"code":0,"data":{"code":code}}),
            &session(1).cookies,
        )
        .unwrap();
        let actual = match state {
            QrStatus::Waiting => "waiting",
            QrStatus::Scanned => "scanned",
            QrStatus::Expired => "expired",
            QrStatus::Confirmed(s) => {
                assert_eq!(s.uid, 1);
                "confirmed"
            }
        };
        assert_eq!(actual, expected);
    }
    assert!(
        parse_poll(
            &serde_json::json!({"code":0,"data":{"code":0}}),
            &BTreeMap::new()
        )
        .is_err()
    );
    assert!(parse_poll(&serde_json::json!({"code":-400}), &BTreeMap::new()).is_err());
    assert!(
        parse_poll(
            &serde_json::json!({"code":0,"data":{"code":123}}),
            &BTreeMap::new()
        )
        .is_err()
    );
}
#[test]
fn cookies_are_filtered_removed_and_redacted() {
    let mut headers = http::HeaderMap::new();
    for value in [
        "SESSDATA=new-secret; Path=/; HttpOnly",
        "bili_jct=csrf; Secure",
        "DedeUserID=1",
        "other=unrelated",
        "sid=; Max-Age=0",
        "bad\tname=secret",
    ] {
        headers.append(
            http::header::SET_COOKIE,
            http::HeaderValue::from_str(value).unwrap(),
        );
    }
    let mut cookies = BTreeMap::from([("sid".into(), "old".into())]);
    collect_cookies(&headers, &mut cookies);
    assert_eq!(cookies.len(), 3);
    assert_eq!(cookies["SESSDATA"], "new-secret");
    assert!(!cookies.contains_key("sid"));
    assert!(!format!("{:?}", session(1)).contains("synthetic-secret"));
}

fn server(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            requests.push(String::from_utf8(bytes).unwrap());
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (address, handle)
}
fn response(body: &str, cookies: &[&str]) -> String {
    let headers = cookies
        .iter()
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .collect::<String>();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n{headers}Connection: close\r\n\r\n{body}",
        body.len()
    )
}
#[compio::test]
async fn actual_qr_http_collects_cookies_and_checks_the_account() {
    let (url, handle) = server(vec![
        response(
            r#"{"code":0,"data":{"qrcode_key":"key+&test","url":"https://account.bilibili.com/h5/account-h5/auth/scan-web?key=synthetic"}}"#,
            &["buvid3=guest-id; Path=/"],
        ),
        response(r#"{"code":0,"data":{"code":86101}}"#, &[]),
        response(r#"{"code":0,"data":{"code":86090}}"#, &[]),
        response(
            r#"{"code":0,"data":{"code":0}}"#,
            &[
                "SESSDATA=synthetic-secret; HttpOnly",
                "bili_jct=csrf",
                "DedeUserID=7",
            ],
        ),
        response(
            r#"{"code":0,"data":{"isLogin":true,"mid":7,"uname":"Test account"}}"#,
            &[],
        ),
    ]);
    let api = super::super::api::ApiState::new(
        Some("MUSIC_U=netease-secret".into()),
        cyper::Client::builder().no_proxy().build().unwrap(),
    )
    .unwrap();
    let client = api.bili;
    let mut qr = client
        .create_qr_at(&format!("{url}/generate"))
        .await
        .unwrap();
    assert!(matches!(
        client
            .poll_qr_at(&mut qr, &format!("{url}/poll"))
            .await
            .unwrap(),
        QrStatus::Waiting
    ));
    assert!(matches!(
        client
            .poll_qr_at(&mut qr, &format!("{url}/poll"))
            .await
            .unwrap(),
        QrStatus::Scanned
    ));
    let QrStatus::Confirmed(session) = client
        .poll_qr_at(&mut qr, &format!("{url}/poll"))
        .await
        .unwrap()
    else {
        panic!("not confirmed");
    };
    assert_eq!(session.cookies["SESSDATA"], "synthetic-secret");
    let AccountStatus::Valid(session) = client
        .check_account_at(session, &format!("{url}/nav"))
        .await
        .unwrap()
    else {
        panic!("not validated");
    };
    assert_eq!(session.nickname, "Test account");
    let requests = handle.join().unwrap();
    assert!(requests[1].contains("qrcode_key=key%2B%26test"));
    assert!(
        requests[1]
            .to_lowercase()
            .contains("cookie: buvid3=guest-id")
    );
    assert!(requests[4].contains("SESSDATA=synthetic-secret"));
    assert!(requests.iter().all(|r| !r.contains("netease-secret")));
    assert!(
        client.auth.snapshot().1.is_none(),
        "Uncommitted QR sessions must not authenticate API clients"
    );
}
#[compio::test]
async fn only_explicit_invalid_login_expires_a_saved_session() {
    let (url, handle) = server(vec![
        response(r#"{"code":-101}"#, &[]),
        response(r#"{"code":0,"data":{"isLogin":false}}"#, &[]),
        response("invalid private response synthetic-secret", &[]),
    ]);
    let client = BiliClient::new().unwrap();
    client.auth.restore(session(1));
    assert!(matches!(
        client.check_account_at(session(1), &url).await.unwrap(),
        AccountStatus::Expired
    ));
    assert!(matches!(
        client.check_account_at(session(1), &url).await.unwrap(),
        AccountStatus::Expired
    ));
    let error = client
        .check_account_at(session(1), &url)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(!error.contains("synthetic-secret"));
    assert!(client.auth.snapshot().1.is_some());
    handle.join().unwrap();
}
#[compio::test]
async fn cdn_transport_does_not_inherit_saved_account_cookies() {
    let (url, handle) = server(vec![response("audio", &[])]);
    let client = BiliClient::new().unwrap();
    client.auth.restore(session(1));
    let clone = client.clone();
    assert_eq!(clone.auth.snapshot().1.unwrap().uid, 1);
    clone.http().get(&url).unwrap().send().await.unwrap();
    let request = handle.join().unwrap().remove(0).to_lowercase();
    assert!(!request.contains("cookie:"));
    assert!(!request.contains("synthetic-secret"));
}
#[compio::test]
#[ignore = "Requires Bilibili QR login network endpoints; does not sign in"]
async fn live_bili_qr_generate_and_poll() {
    let client = BiliClient::new().unwrap();
    let mut qr = client.create_qr().await.unwrap();
    let code = qrcode::QrCode::new(qr.url.as_bytes()).unwrap();
    assert!(code.width() > 0);
    assert!(matches!(
        client.poll_qr(&mut qr).await.unwrap(),
        QrStatus::Waiting
    ));
    assert!(client.auth.snapshot().1.is_none());
    eprintln!("Bilibili QR generated and polled successfully; no account signed in");
}
