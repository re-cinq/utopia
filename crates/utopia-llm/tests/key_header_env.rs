//! The key headers are read once per process, so they are set here, in a test binary of its own, before any client is built.
//! The unit tests in `lib.rs` cover the header logic; this one covers that each env var reaches its own kind of client and no other.

#[tokio::test]
async fn chat_and_embeddings_each_take_their_own_header() {
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
    std::env::set_var(utopia_llm::CHAT_KEY_HEADER_ENV, "x-api-key");
    std::env::set_var(
        utopia_llm::EMBED_KEY_HEADER_ENV,
        "Ocp-Apim-Subscription-Key",
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let uri = server.uri();
    let (key, model) = (Some("k3y"), "m");
    let ask = [utopia_llm::ChatMessage {
        role: "user".into(),
        content: "x".into(),
    }];
    assert!(utopia_llm::LlmClient::for_chat(&uri, key, model)
        .chat(&ask)
        .await
        .is_err());
    assert!(utopia_llm::LlmClient::for_embeddings(&uri, key, model)
        .embed(&["x".to_string()])
        .await
        .is_err());
    assert!(utopia_llm::LlmClient::new(&uri, key, model)
        .embed(&["x".to_string()])
        .await
        .is_err());
    let sent: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            ["authorization", "x-api-key", "ocp-apim-subscription-key"]
                .map(|h| r.headers.get(h).map(|v| v.to_str().unwrap().to_string()))
        })
        .collect();
    let k = || Some("k3y".to_string());
    assert_eq!(
        sent,
        [
            [None, k(), None],
            [None, None, k()],
            [Some("Bearer k3y".to_string()), None, None],
        ]
    );
}
