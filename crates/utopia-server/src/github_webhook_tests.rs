//! Signatures are real HMAC-SHA256 values over the raw delivery bytes.
use super::{signature_matches, wakes};
use crate::github_app::{tests::load, GithubApp, GithubApps};
use serde_json::{json, Value};

const DOCUMENTED_SECRET: &str = "It's a Secret to Everybody";
const DOCUMENTED_BODY: &[u8] = b"Hello, World!";
const DOCUMENTED_HEADER: &str =
    "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
const DOCUMENTED_HEX: &str = "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
const EMPTY_KEY_HEADER: &str =
    "sha256=2bbcfa9524f3218c7a34b30e6936f8b1a4516cb097f1a85a1c7d98b5977ec769";
const OTHER_SECRET_HEADER: &str =
    "sha256=1a6cbb4b6a4d26751dd19c1594688dfb2d5bdccd18658f0089b7d826c26bcd93";

fn apps_with(secret: &str, previous: Option<&str>) -> GithubApps {
    let mut config: Value = crate::github_app::tests::app("github.com");
    config["webhook_secret"] = json!(secret);
    config["webhook_secret_previous"] = json!(previous);
    load(vec![config]).unwrap()
}

fn the_app(apps: &GithubApps) -> &GithubApp {
    &apps.for_host("github.com").unwrap().app
}

#[test]
fn a_delivery_without_a_signature_is_refused() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);

    assert!(!signature_matches(app, DOCUMENTED_BODY, None));
}

#[test]
fn a_delivery_signed_with_another_secret_is_refused() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);

    assert!(!signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(OTHER_SECRET_HEADER)
    ));
}

#[test]
fn a_signature_over_different_bytes_is_refused() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);

    assert!(!signature_matches(
        app,
        b"Hello, World!\n",
        Some(DOCUMENTED_HEADER)
    ));
}

#[test]
fn a_signature_without_the_sha256_prefix_is_refused() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);
    let sha1_prefixed = format!("sha1={DOCUMENTED_HEX}");

    assert!(!signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(DOCUMENTED_HEX)
    ));
    assert!(!signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(&sha1_prefixed)
    ));
}

#[test]
fn a_signature_that_is_not_hex_is_refused() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);
    let not_hex = format!("sha256={}", "zz".repeat(32));
    let truncated = &DOCUMENTED_HEADER[..DOCUMENTED_HEADER.len() - 1];

    assert!(!signature_matches(app, DOCUMENTED_BODY, Some(&not_hex)));
    assert!(!signature_matches(app, DOCUMENTED_BODY, Some(truncated)));
}

#[test]
fn an_empty_previous_secret_never_matches() {
    let apps = apps_with(DOCUMENTED_SECRET, Some(""));
    let app = the_app(&apps);

    assert!(!signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(EMPTY_KEY_HEADER)
    ));
}

#[test]
fn githubs_documented_example_is_accepted() {
    let apps = apps_with(DOCUMENTED_SECRET, None);
    let app = the_app(&apps);

    assert!(signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(DOCUMENTED_HEADER)
    ));
}

#[test]
fn a_delivery_signed_with_the_previous_secret_is_accepted() {
    let apps = apps_with("rotated-in", Some(DOCUMENTED_SECRET));
    let app = the_app(&apps);

    assert!(signature_matches(
        app,
        DOCUMENTED_BODY,
        Some(DOCUMENTED_HEADER)
    ));
}

#[test]
fn a_source_without_a_host_is_on_github_com() {
    let absent = json!({"repo": "acme/widgets"});
    let empty = json!({"repo": "acme/widgets", "host": ""});

    let wakes_on = |config: &Value, host| wakes("push", "github_repo", config, host);

    assert_eq!(
        [
            wakes_on(&absent, "github.com"),
            wakes_on(&empty, "github.com"),
            wakes_on(&absent, "acme.ghe.com"),
            wakes_on(&empty, "acme.ghe.com"),
        ],
        [true, true, false, false]
    );
}

#[test]
fn a_source_with_an_unusable_host_never_wakes() {
    let wakes_on = |host: &str| {
        let config = json!({"repo": "acme/widgets", "host": host});
        wakes("push", "github_repo", &config, host)
    };

    assert_eq!([wakes_on("http://x"), wakes_on("x/y")], [false, false]);
}

#[test]
fn include_pull_requests_must_be_true_not_just_present() {
    let wakes_with = |flag: Value| {
        let config = json!({"repo": "acme/widgets", "include_pull_requests": flag});
        wakes("pull_request", "github_issues", &config, "github.com")
    };

    assert_eq!(
        [
            wakes_with(json!("true")),
            wakes_with(json!(1)),
            wakes_with(Value::Null),
            wakes_with(json!(true)),
        ],
        [false, false, false, true]
    );
}

#[test]
fn an_unknown_event_wakes_nothing() {
    let config = json!({"repo": "acme/widgets", "include_pull_requests": true});

    let woken: Vec<bool> = ["release", "star"]
        .into_iter()
        .flat_map(|event| {
            ["github_repo", "github_issues"].map(|kind| wakes(event, kind, &config, "github.com"))
        })
        .collect();

    assert_eq!(woken, [false; 4]);
}
