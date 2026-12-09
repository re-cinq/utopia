//! The Google identity host is read once per process, so it is set here, in a test binary of its own, before any client is built.
//! The unit tests in `lib.rs` cover the identity itself; this one covers that the pod's token reaches only a keyless client for the named host.

#[tokio::test]
async fn only_a_keyless_client_for_the_named_host_carries_the_metadata_servers_token() {
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };
    let metadata = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/computeMetadata/v1/instance/service-accounts/default/token",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "ya29.from-metadata",
            "expires_in": 3599,
            "token_type": "Bearer",
        })))
        .mount(&metadata)
        .await;
    let completion = ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": "hello"}}]
    }));
    let vertex = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    for server in [&vertex, &elsewhere] {
        Mock::given(method("POST"))
            .respond_with(completion.clone())
            .mount(server)
            .await;
    }
    std::env::set_var(
        utopia_llm::GOOGLE_IDENTITY_FOR_ENV,
        vertex.address().to_string(),
    );
    std::env::set_var("GCE_METADATA_HOST", metadata.address().to_string());
    let ask = [utopia_llm::ChatMessage {
        role: "user".into(),
        content: "x".into(),
    }];
    for (server, key) in [(&vertex, None), (&elsewhere, None), (&vertex, Some("k3y"))] {
        utopia_llm::LlmClient::for_chat(&server.uri(), key, "m")
            .chat(&ask)
            .await
            .unwrap();
    }
    let authorizations = |requests: Vec<wiremock::Request>| -> Vec<Option<String>> {
        requests
            .iter()
            .map(|r| {
                r.headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap().to_string())
            })
            .collect()
    };
    assert_eq!(
        (
            authorizations(vertex.received_requests().await.unwrap()),
            authorizations(elsewhere.received_requests().await.unwrap()),
        ),
        (
            vec![
                Some("Bearer ya29.from-metadata".to_string()),
                Some("Bearer k3y".to_string())
            ],
            vec![None],
        )
    );
}
