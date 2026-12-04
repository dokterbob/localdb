use super::*;

// -----------------------------------------------------------------
// Paste: the redirect URL or bare code typed back into the prompt
// -----------------------------------------------------------------

/// A fake "browser" that submits the consent form but does not follow the
/// redirect — as when the loopback listener is unreachable from where the
/// browser runs. The resulting redirect URL (`Location`), or just its code
/// when `bare_code`, is sent as pasted lines, after any `junk` lines.
fn browser_that_cannot_reach_the_listener(
    credential: String,
    junk: Vec<String>,
    bare_code: bool,
    paste_tx: tokio::sync::mpsc::UnboundedSender<String>,
) -> impl Fn(&str) -> bool + Send + 'static {
    move |authorize_url: &str| {
        let authorize_url = authorize_url.to_string();
        let credential = credential.clone();
        let junk = junk.clone();
        let paste_tx = paste_tx.clone();
        tokio::spawn(async move {
            let parsed = reqwest::Url::parse(&authorize_url).unwrap();
            let mut pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
            pairs.push(("credential".to_string(), credential));
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let base = format!(
                "{}://{}:{}",
                parsed.scheme(),
                parsed.host_str().unwrap(),
                parsed.port().unwrap()
            );
            let resp = client
                .post(format!("{base}/authorize"))
                .form(&pairs)
                .send()
                .await
                .unwrap();
            let location = resp.headers()["location"].to_str().unwrap().to_string();
            for line in junk {
                paste_tx.send(line).unwrap();
            }
            let pasted = if bare_code {
                let url = reqwest::Url::parse(&location).unwrap();
                let code = url
                    .query_pairs()
                    .find(|(k, _)| k == "code")
                    .unwrap()
                    .1
                    .into_owned();
                format!("  {code}  \n")
            } else {
                format!("{location}\n")
            };
            paste_tx.send(pasted).unwrap();
        });
        true
    }
}

async fn assert_paste_login_succeeds(bare_code: bool, junk: Vec<String>) {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let user = state
        .auth()
        .create_user("paster", Role::Admin)
        .await
        .unwrap();
    let api_key = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let ctx = ctx_for(&dir);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let opener = browser_that_cannot_reach_the_listener(api_key, junk, bare_code, tx);
    let bearer = perform_login(
        &ctx,
        &base_url,
        false,
        opener,
        Some(rx),
        std::time::Duration::from_secs(30),
    )
    .await
    .expect("a pasted redirect must complete the login");

    let result = build_login_result(&ctx, &base_url, &bearer).await;
    assert_eq!(result.name.as_deref(), Some("paster"));
    let credentials_file = crate::credentials::credentials_path(&dir.path().join("config.yaml"));
    let entry = crate::credentials::lookup_entry(&credentials_file, &base_url)
        .expect("credentials.json must have an entry after a pasted login");
    assert!(
        entry.access_token.as_deref() == Some(bearer.as_str()),
        "the persisted access token is the login's bearer"
    );
}

#[tokio::test]
async fn perform_login_completes_from_a_pasted_redirect_url() {
    assert_paste_login_succeeds(false, vec![]).await;
}

#[tokio::test]
async fn perform_login_completes_from_a_pasted_bare_code() {
    assert_paste_login_succeeds(true, vec![]).await;
}

/// Invalid pastes are reported and the wait continues; the first valid
/// paste still completes the login.
#[tokio::test]
async fn perform_login_survives_invalid_pastes_before_a_valid_one() {
    assert_paste_login_succeeds(
        false,
        vec![
            "\n".to_string(),
            "/callback?code=not-a-url\n".to_string(),
            "http://127.0.0.1:1/callback?code=x&state=y\n".to_string(),
        ],
    )
    .await;
}

/// With a paste source open but silent, the browser's callback alone
/// completes the login — no keystroke needed.
#[tokio::test]
async fn perform_login_callback_wins_while_the_paste_source_stays_open() {
    let (dir, state, base_url) = spawn_test_daemon().await;
    let user = state
        .auth()
        .create_user("clicker", Role::Admin)
        .await
        .unwrap();
    let api_key = state.auth().issue_api_key(&user.id).await.unwrap().secret;
    let ctx = ctx_for(&dir);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tx.send("not a valid paste?code=\n".to_string()).unwrap();
    let result = perform_login(
        &ctx,
        &base_url,
        false,
        fake_browser_opener(api_key),
        Some(rx),
        std::time::Duration::from_secs(30),
    )
    .await;
    assert!(result.is_ok(), "{:?}", result.err());
    drop(tx);
}

/// `--no-browser` never calls the opener; the listener still waits out its
/// deadline for a callback or a paste.
#[tokio::test]
async fn perform_login_no_browser_never_calls_the_opener() {
    let (dir, _state, base_url) = spawn_test_daemon().await;
    let ctx = ctx_for(&dir);

    let opener_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opener_called_clone = opener_called.clone();
    let opener = move |_: &str| {
        opener_called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        true
    };
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let result = perform_login(
        &ctx,
        &base_url,
        true,
        opener,
        Some(rx),
        std::time::Duration::from_millis(200),
    )
    .await;
    assert!(
        !opener_called.load(std::sync::atomic::Ordering::SeqCst),
        "--no-browser must never open a browser"
    );
    assert!(
        result.is_err(),
        "with no callback and nothing pasted, login waits out its deadline"
    );
}
