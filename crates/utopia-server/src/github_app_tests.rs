//! The GitHub Apps config is refused loudly when an app is ambiguous or unusable,
//! so a bad deployment fails at startup instead of at the first token mint.
use super::{parse_apps, GithubApps};
use serde_json::{json, Value};

const TEST_KEY: &str = "
-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCnq/YQZBSH6Etk
1wue4svndDdVPoaz1M+4fShWke7HnVKOpW+RFzNn2D+3La6U9DaYP7J43kFbIqo6
vSoc2uYpXHhadhD76xgffv2hNoz4xUqEbm/6/kW4EPwwXJWpCa44ICLSzgH130Nl
4Ot4QYkN4EIBFnqVBDZsbtttjVHE3gzTV4MhuNAz/Prynz5lO+7qvZz+WCeTuR7O
PzzukBjRKLRe1C0/kHgyVQbQzQXkj2psxa48S6XF5o4JaYeYmeqBWYmkG0TWX8gu
EVYt8fjxMcgCW+/ZeJ+EbuJy9Y4aP0J+GzYC7ZuBsnu8ATtrHrcZP71QdogDG88K
QHoZ1iahAgMBAAECggEACobSx3upCFFOrnGL0rlVaN4UfT8UMOUa92+wISM/VPvt
C3SaeQb2XL4oXeU50TM13EAfgdQeUUzvWAm5Q5+AlLcv/Sntbgt3875CySTGG/Yy
8/aFBEKDeQdj9dtSMA8iB3cJCKgTWm7ead6BmgavRpY+Ppg9MO7XRd592zZknFHk
X1fRvil/wD9Bh/KNZQmDyVNqLeWcXG96Hed/E6Xstm4AdNVjR8GvIXNB5C047iMh
fubQfeAC2C6lus5a+7NZDJtmEd9SUXvPywsz2Nf+84RtMvrxR6VQqchmVq3UBg4v
YxkINs+iMYGF3SnwHHwFcZhwTmOpDeGmWE3+5HDu+QKBgQDl7TzUwl6n6PHu9D00
n91EZwEUvMkKPUA77Mpn4d76mq4WO02EmeJYTGn/iwvDlBEN6vSP5usqXZjlCl73
+vZE6wkroCAe7rLFiZ33qPA2E64wqYn97XFaWvDqHqFvWjeoPGVwwx1pbNHybMf+
FjfETenBNNm/mI+omitTJ+YdFQKBgQC6r3bKfyGLJM8kznAj/Z8S3aFfk5uaxLQF
qyHVUhDhtsLcbiLiMNXL1PhqVEamXwyN+BtiK+hiwbZpSXMqCjDWVqrKog4c7SyS
uCyiDi2rYHYjcFR+z7Z9nqWArWpxsfyAA4b2YYOqf2nkkrZgPceQO25Bnf6QQs7V
tiavhQi+XQKBgQCx0+VLbDUHSnvrYwz/aXEZmUzVvBkFCVBnyIDXDXOGgSGJYj5X
AylzP05v7RuhHSB/kiuqLF/PeWpqIrZGttvHe7yw9/w/0D+F1iTNyeRW/qunSUjH
kuArkNBpUl1rIOyQ+n0+VDmoMxjBlW6sToS9F8Flw7lxnM3nCa3ed6pa7QKBgBIf
Wm7J7J2vUxSFnclAo6KXNUUr9R0PH1K1jDFDKDRhI4V2g5hlmTuSTxMzXzBjZbqa
bT4YeRStLWIHKVDZcGg+PZIyLSCNvZf4nQyWR8StNoq2Kt2smFCViAd3zi9/Ub2z
mfRs/vUcLVFtFJs/JBJSUp+4ELA8bAu/BP5g8bpZAoGAQtbH1iz77msFs9oMURI2
oDCRgFtA9xVNSmQjWMbxgt/VWXzAOu7m5Au16i1hwqilusJROnrL78lOr9pKZkEn
1YKSX6ZEzye6Qy6NFreVFAN8YTWuR3pL5ck+qZZ60SBqgJqr85kjv4Wrg0Zq9lTp
EFySiChv3t8ZqlC/CzUivaw=
-----END PRIVATE KEY-----
";

fn app(host: &str) -> Value {
    json!({
        "host": host,
        "app_id": 123,
        "slug": "utopia-test",
        "private_key": TEST_KEY.trim(),
        "webhook_secret": "whsec",
    })
}

fn with(mut app: Value, field: &str, value: Value) -> Value {
    app[field] = value;
    app
}

fn load(apps: Vec<Value>) -> anyhow::Result<GithubApps> {
    parse_apps(&Value::Array(apps).to_string())
}

fn refusal(apps: Vec<Value>) -> String {
    load(apps).unwrap_err().to_string()
}

#[test]
fn refuses_two_apps_for_the_same_host() {
    assert_eq!(
        refusal(vec![app("acme.ghe.com"), app("acme.ghe.com")]),
        "two github apps are configured for host \"acme.ghe.com\""
    );
}

#[test]
fn refuses_empty_host_and_github_com_as_the_same_host() {
    assert_eq!(
        refusal(vec![app(""), app("github.com")]),
        "two github apps are configured for host \"github.com\""
    );
}

#[test]
fn refuses_a_private_key_that_is_not_an_rsa_pem() {
    let bad = with(app("acme.ghe.com"), "private_key", json!("not a pem"));
    assert_eq!(
        refusal(vec![bad]),
        "github app for host \"acme.ghe.com\" has a private_key that is not an RSA PEM"
    );
}

#[test]
fn refuses_a_plain_http_host() {
    assert_eq!(
        refusal(vec![app("http://acme.ghe.com")]),
        "github host \"http://acme.ghe.com\" must use https"
    );
}

#[test]
fn refuses_a_host_with_a_path() {
    assert_eq!(
        refusal(vec![app("acme.ghe.com/api")]),
        "github host \"acme.ghe.com/api\" must be a host name without a path"
    );
}

#[test]
fn refuses_an_empty_webhook_secret() {
    let bad = with(app("acme.ghe.com"), "webhook_secret", json!(""));
    assert_eq!(
        refusal(vec![bad]),
        "github app for host \"acme.ghe.com\" has an empty webhook_secret"
    );
}

#[test]
fn finds_apps_by_normalised_host_and_none_for_an_unconfigured_host() {
    let apps = load(vec![app("github.com"), app("acme.ghe.com")]).unwrap();
    let hosts: Vec<Option<&str>> = ["", "github.com", "https://acme.ghe.com", "other.ghe.com"]
        .into_iter()
        .map(|host| apps.for_host(host).map(|found| found.host.as_str()))
        .collect();
    assert_eq!(
        hosts,
        [
            Some("github.com"),
            Some("github.com"),
            Some("acme.ghe.com"),
            None
        ]
    );
}

#[test]
fn debug_output_redacts_webhook_secrets() {
    let entry = with(
        app("acme.ghe.com"),
        "webhook_secret_previous",
        json!("whsec-old"),
    );
    let apps = load(vec![entry]).unwrap();
    let printed = format!("{:?}", apps.for_host("acme.ghe.com").unwrap());
    assert!(!printed.contains("whsec"), "{printed}");
}
