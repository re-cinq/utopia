//! `UTOPIA_LLM_API_KEY_HEADER` is read once per process, so it is set here, in a test binary of its own, before any client is built.
//! The unit tests in `lib.rs` cover the header logic; this one covers that the deployment's env var reaches it.

#[tokio::test]
async fn the_env_var_moves_the_key_out_of_authorization() {
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
    std::env::set_var(utopia_llm::API_KEY_HEADER_ENV, "x-api-key");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = utopia_llm::LlmClient::new(&server.uri(), Some("k3y"), "m");
    assert!(client.embed(&["x".to_string()]).await.is_err());
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].headers.get("x-api-key").unwrap(), "k3y");
    assert!(sent[0].headers.get("authorization").is_none());
}
