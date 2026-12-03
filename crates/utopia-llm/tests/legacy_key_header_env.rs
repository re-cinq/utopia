//! `UTOPIA_LLM_API_KEY_HEADER`, the single switch that came first, still moves both keys where the specific variables are unset.
//! A test binary of its own, because the headers are read once per process.

#[tokio::test]
async fn the_first_single_switch_still_moves_chat_and_embedding_keys() {
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
    std::env::remove_var(utopia_llm::CHAT_KEY_HEADER_ENV);
    std::env::set_var(utopia_llm::LEGACY_KEY_HEADER_ENV, "x-api-key");
    std::env::set_var(utopia_llm::EMBED_KEY_HEADER_ENV, " ");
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
    let sent: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            ["authorization", "x-api-key"]
                .map(|h| r.headers.get(h).map(|v| v.to_str().unwrap().to_string()))
        })
        .collect();
    assert_eq!(sent, vec![[None, Some("k3y".to_string())]; 2]);
}
