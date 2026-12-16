//! The GitHub Apps config is refused loudly when an app is ambiguous or unusable,
//! so a bad deployment fails at startup instead of at the first token mint.
use super::{app_jwt, apps_from_file, parse_apps, parse_apps_through, ConfiguredApp, GithubApps};
use serde_json::{json, Value};
use wiremock::matchers::{body_json, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

const TEST_PUBLIC_KEY: &str = "
-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAp6v2EGQUh+hLZNcLnuLL
53Q3VT6Gs9TPuH0oVpHux51SjqVvkRczZ9g/ty2ulPQ2mD+yeN5BWyKqOr0qHNrm
KVx4WnYQ++sYH379oTaM+MVKhG5v+v5FuBD8MFyVqQmuOCAi0s4B9d9DZeDreEGJ
DeBCARZ6lQQ2bG7bbY1RxN4M01eDIbjQM/z68p8+ZTvu6r2c/lgnk7kezj887pAY
0Si0XtQtP5B4MlUG0M0F5I9qbMWuPEulxeaOCWmHmJnqgVmJpBtE1l/ILhFWLfH4
8THIAlvv2XifhG7icvWOGj9Cfhs2Au2bgbJ7vAE7ax63GT+9UHaIAxvPCkB6GdYm
oQIDAQAB
-----END PUBLIC KEY-----
";

pub(crate) fn app(host: &str) -> Value {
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

pub(crate) fn load(apps: Vec<Value>) -> anyhow::Result<GithubApps> {
    parse_apps(&Value::Array(apps).to_string())
}

pub(crate) fn load_served_by(apps: Vec<Value>, api_base: &str) -> anyhow::Result<GithubApps> {
    parse_apps_through(&Value::Array(apps).to_string(), |host| {
        let mut api = crate::github_issues::github_api(Some(host))?;
        api.base = api_base.to_string();
        api.reach = crate::http_fetch::Reach::Operator;
        Ok(api)
    })
}

fn refusal(apps: Vec<Value>) -> String {
    load(apps).unwrap_err().to_string()
}

fn boot_error(file_content: &str) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apps.json");
    std::fs::write(&file, file_content).unwrap();
    let path = file.to_string_lossy().into_owned();
    (apps_from_file(Some(&path)).unwrap_err().to_string(), path)
}

#[test]
fn a_malformed_apps_file_never_repeats_its_contents_in_the_error() {
    let valid_config = Value::Array(vec![with(
        app("github.com"),
        "webhook_secret",
        json!("s3cret-webhook"),
    )])
    .to_string();
    let double_encoded = serde_json::to_string(&valid_config).unwrap();

    let error = format!("{:#}", parse_apps(&double_encoded).unwrap_err());

    assert_eq!(
        (
            error.contains("s3cret-webhook"),
            error.contains("PRIVATE KEY")
        ),
        (false, false)
    );
}

#[test]
fn a_named_apps_file_that_does_not_exist_stops_boot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("missing.json")
        .to_string_lossy()
        .into_owned();
    let message = apps_from_file(Some(&path)).unwrap_err().to_string();
    assert_eq!(
        message,
        format!("UTOPIA_GITHUB_APPS_FILE {path}: No such file or directory (os error 2)")
    );
}

#[test]
fn an_apps_file_that_is_not_json_stops_boot() {
    let (message, path) = boot_error("[");
    assert_eq!(
        message,
        format!("UTOPIA_GITHUB_APPS_FILE {path}: EOF while parsing a list at line 1 column 1")
    );
}

#[test]
fn an_apps_file_with_a_bad_app_stops_boot_with_that_apps_reason() {
    let duplicated = json!([app("acme.ghe.com"), app("acme.ghe.com")]).to_string();
    let (message, path) = boot_error(&duplicated);
    assert_eq!(
        message,
        format!(
            "UTOPIA_GITHUB_APPS_FILE {path}: two github apps are configured for host \"acme.ghe.com\""
        )
    );
}

#[test]
fn no_apps_file_means_no_app() {
    let apps = apps_from_file(None).unwrap();
    assert!(apps.for_host("github.com").is_none());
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
        .map(|host| apps.for_host(host).map(|found| found.app.host.as_str()))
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
    let printed = format!("{:?}", apps.for_host("acme.ghe.com").unwrap().app);
    assert!(!printed.contains("whsec"), "{printed}");
}

const NOW: i64 = 1_700_000_000;
const EXPIRES_IN_AN_HOUR: &str = "2023-11-14T23:13:20Z";
const EXPIRES_IN_FORTY_MINUTES: &str = "2023-11-14T22:53:20Z";

pub(crate) fn github_com() -> GithubApps {
    load(vec![app("github.com")]).unwrap()
}

fn minter(server: &MockServer) -> ConfiguredApp {
    load_served_by(vec![app("github.com")], &server.uri())
        .unwrap()
        .0
        .remove("github.com")
        .unwrap()
}

pub(crate) fn state_in(
    pool: sqlx::PgPool,
    dir: &tempfile::TempDir,
) -> anyhow::Result<crate::state::AppState> {
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = std::sync::Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    Ok(crate::state::AppState::new(
        pool,
        &cfg,
        search,
        "test-only".into(),
    ))
}

pub(crate) fn decode_app_jwt(jwt: &str) -> jsonwebtoken::TokenData<Value> {
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.validate_exp = false;
    validation.required_spec_claims.clear();
    jsonwebtoken::decode::<Value>(
        jwt,
        &jsonwebtoken::DecodingKey::from_rsa_pem(TEST_PUBLIC_KEY.trim().as_bytes()).unwrap(),
        &validation,
    )
    .unwrap()
}

fn grant_request(repo_name: &str) -> Value {
    json!({
        "repositories": [repo_name],
        "permissions": {
            "contents": "read",
            "issues": "read",
            "pull_requests": "read",
            "metadata": "read"
        }
    })
}

fn grant(token: &str, expires_at: &str) -> Value {
    json!({"token": token, "expires_at": expires_at})
}

async fn mount_answer(server: &MockServer, status: u16, answer: Value, requests: u64) {
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(status).set_body_json(answer))
        .expect(requests)
        .mount(server)
        .await;
}

async fn mint(minter: &ConfiguredApp, repo: &str) -> anyhow::Result<String> {
    minter.installation_token(42, repo, NOW).await
}

async fn mint_error(server: &MockServer, repo: &str) -> String {
    mint(&minter(server), repo).await.unwrap_err().to_string()
}

async fn mint_twice(server: &MockServer) -> (String, String) {
    let minter = minter(server);
    (
        mint(&minter, "owner/name").await.unwrap(),
        mint(&minter, "owner/name").await.unwrap(),
    )
}

#[test]
fn the_app_jwt_is_rs256_and_lives_under_ten_minutes() {
    let jwt = app_jwt(&github_com().for_host("github.com").unwrap().app, NOW).unwrap();

    let decoded = decode_app_jwt(&jwt);

    assert_eq!(decoded.header.alg, jsonwebtoken::Algorithm::RS256);
    assert_eq!(
        decoded.claims,
        json!({"iss": 123, "iat": NOW - 60, "exp": NOW + 540})
    );
}

#[tokio::test]
async fn a_token_is_scoped_to_the_one_repo_and_read_permissions_and_signed_by_the_app() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .and(body_json(grant_request("name")))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(grant("ghs_test", EXPIRES_IN_AN_HOUR)),
        )
        .mount(&server)
        .await;

    let token = mint(&minter(&server), "owner/name").await.unwrap();

    let requests = server.received_requests().await.unwrap();
    let authorization = requests[0].headers["authorization"].to_str().unwrap();
    let claims = decode_app_jwt(authorization.strip_prefix("Bearer ").unwrap()).claims;
    assert_eq!(
        (token, claims),
        (
            "ghs_test".to_string(),
            json!({"iss": 123, "iat": NOW - 60, "exp": NOW + 540})
        )
    );
}

#[tokio::test]
async fn a_token_with_an_hour_left_is_reused() {
    let server = MockServer::start().await;
    mount_answer(&server, 201, grant("ghs_test", EXPIRES_IN_AN_HOUR), 1).await;

    let tokens = mint_twice(&server).await;

    server.verify().await;
    assert_eq!(tokens, ("ghs_test".to_string(), "ghs_test".to_string()));
}

#[tokio::test]
async fn a_cached_token_with_less_than_forty_five_minutes_left_is_not_handed_out() {
    let server = MockServer::start().await;
    for (token, expires_at) in [
        ("ghs_first", EXPIRES_IN_FORTY_MINUTES),
        ("ghs_second", EXPIRES_IN_AN_HOUR),
    ] {
        Mock::given(method("POST"))
            .and(path("/app/installations/42/access_tokens"))
            .respond_with(ResponseTemplate::new(201).set_body_json(grant(token, expires_at)))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }

    let tokens = mint_twice(&server).await;

    server.verify().await;
    assert_eq!(tokens, ("ghs_first".to_string(), "ghs_second".to_string()));
}

#[tokio::test]
async fn a_token_for_one_repo_is_not_handed_out_for_another() {
    let server = MockServer::start().await;
    for repo in ["a", "b"] {
        Mock::given(method("POST"))
            .and(path("/app/installations/42/access_tokens"))
            .and(body_json(grant_request(repo)))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(grant(&format!("ghs_{repo}"), EXPIRES_IN_AN_HOUR)),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let minter = minter(&server);

    let first = mint(&minter, "owner/a").await.unwrap();
    let second = mint(&minter, "owner/b").await.unwrap();

    server.verify().await;
    assert_eq!((first, second), ("ghs_a".to_string(), "ghs_b".to_string()));
}

#[tokio::test]
async fn a_github_refusal_of_the_token_exchange_keeps_githubs_reason() {
    let server = MockServer::start().await;
    mount_answer(&server, 404, json!({"message": "Not Found"}), 1).await;

    assert_eq!(
        mint_error(&server, "acme/widgets").await,
        "github refused the installation token exchange (404 Not Found): Not Found"
    );
}

#[tokio::test]
async fn a_jwt_github_cannot_decode_is_refused_with_its_reason() {
    let server = MockServer::start().await;
    mount_answer(
        &server,
        401,
        json!({"message": "A JSON web token could not be decoded"}),
        1,
    )
    .await;

    assert_eq!(
        mint_error(&server, "owner/name").await,
        "github refused the installation token exchange (401 Unauthorized): A JSON web token could not be decoded"
    );
}

#[tokio::test]
async fn a_repo_that_is_not_owner_slash_name_is_refused_before_any_request() {
    let server = MockServer::start().await;
    mount_answer(&server, 201, json!({}), 0).await;

    assert_eq!(
        mint_error(&server, "name").await,
        "repo \"name\" must be owner/name"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn an_answer_without_a_token_is_refused() {
    let server = MockServer::start().await;
    mount_answer(&server, 201, json!({"expires_at": EXPIRES_IN_AN_HOUR}), 1).await;

    assert_eq!(
        mint_error(&server, "owner/name").await,
        "github answered without a token"
    );
}

#[tokio::test]
async fn an_answer_without_an_expiry_is_refused_and_not_cached() {
    let server = MockServer::start().await;
    mount_answer(&server, 201, json!({"token": "ghs_x"}), 2).await;
    let minter = minter(&server);

    let refusals = [
        mint(&minter, "owner/name").await.unwrap_err().to_string(),
        mint(&minter, "owner/name").await.unwrap_err().to_string(),
    ];

    server.verify().await;
    assert_eq!(refusals, ["github answered without an expires_at"; 2]);
}

#[tokio::test]
async fn an_expiry_that_is_not_rfc3339_is_refused() {
    let server = MockServer::start().await;
    mount_answer(&server, 201, grant("ghs_x", "tomorrow"), 1).await;

    assert_eq!(
        mint_error(&server, "owner/name").await,
        "github answered with an unreadable expires_at \"tomorrow\""
    );
}

fn listed(id: i64) -> Value {
    json!({
        "id": id,
        "account": {"login": format!("acme-{id}"), "type": "Organization"},
        "repository_selection": "all",
        "suspended_at": null,
    })
}

async fn mount_first_page(server: &MockServer, links: &[String]) {
    let mut answer = ResponseTemplate::new(200).set_body_json(json!([listed(101)]));
    for link in links {
        answer = answer.append_header("Link", link.as_str());
    }
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(query_param_is_missing("page"))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn mount_second_page(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([listed(102)])))
        .mount(server)
        .await;
}

async fn installation_ids(server: &MockServer) -> Vec<i64> {
    minter(server)
        .installations(NOW)
        .await
        .unwrap()
        .into_iter()
        .map(|installation| installation.id)
        .collect()
}

#[tokio::test]
async fn a_next_page_on_another_origin_is_refused_and_never_sent_the_app_token() {
    let github = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    mount_first_page(
        &github,
        &[format!(
            "<{}/app/installations?per_page=100&page=2>; rel=\"next\"",
            elsewhere.uri()
        )],
    )
    .await;
    mount_second_page(&elsewhere).await;

    let outcome = minter(&github).installations(NOW).await;

    assert_eq!(
        (
            outcome.is_err(),
            elsewhere.received_requests().await.unwrap().len()
        ),
        (true, 0)
    );
}

#[tokio::test]
async fn a_next_page_named_in_a_second_link_header_is_followed() {
    let server = MockServer::start().await;
    mount_first_page(
        &server,
        &[
            format!(
                "<{}/app/installations?per_page=100&page=1>; rel=\"first\"",
                server.uri()
            ),
            format!(
                "<{}/app/installations?per_page=100&page=2>; rel=\"next\"",
                server.uri()
            ),
        ],
    )
    .await;
    mount_second_page(&server).await;

    assert_eq!(installation_ids(&server).await, vec![101, 102]);
}

#[tokio::test]
async fn an_unquoted_next_relation_is_followed() {
    let server = MockServer::start().await;
    mount_first_page(
        &server,
        &[format!(
            "<{}/app/installations?per_page=100&page=2>; rel=next",
            server.uri()
        )],
    )
    .await;
    mount_second_page(&server).await;

    assert_eq!(installation_ids(&server).await, vec![101, 102]);
}

#[tokio::test]
async fn a_redirect_from_the_app_api_is_not_followed_and_never_reaches_the_other_server() {
    let github = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(
            ResponseTemplate::new(302)
                .append_header("Location", format!("{}/app/installations", elsewhere.uri())),
        )
        .mount(&github)
        .await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([listed(101)])))
        .mount(&elsewhere)
        .await;

    let outcome = minter(&github).installations(NOW).await;

    assert_eq!(
        (
            outcome.is_err(),
            elsewhere.received_requests().await.unwrap().len()
        ),
        (true, 0)
    );
}

#[tokio::test]
async fn a_next_relation_with_spaces_around_the_equals_sign_is_followed() {
    let server = MockServer::start().await;
    mount_first_page(
        &server,
        &[format!(
            "<{}/app/installations?per_page=100&page=2>; rel = \"next\"",
            server.uri()
        )],
    )
    .await;
    mount_second_page(&server).await;

    assert_eq!(installation_ids(&server).await, vec![101, 102]);
}
