//! The Google identity base URL is read once per process, so it is set here, in a test binary of its own, before any client is built.
//! The unit tests in `lib.rs` cover the identity itself; this one covers that the pod's token reaches only a keyless client whose base URL is the named one or lies under it at a path-segment boundary.

#[tokio::test]
async fn only_a_keyless_client_under_the_named_base_url_carries_the_metadata_servers_token() {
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
        format!("{}/v1/projects/ours/locations/global", vertex.uri()),
    );
    std::env::set_var("GCE_METADATA_HOST", metadata.address().to_string());
    let ask = [utopia_llm::ChatMessage {
        role: "user".into(),
        content: "x".into(),
    }];
    let ours = format!(
        "{}/v1/projects/ours/locations/global/endpoints/openapi",
        vertex.uri()
    );
    let theirs = format!(
        "{}/v1/projects/theirs/locations/global/endpoints/openapi",
        vertex.uri()
    );
    let sibling = format!(
        "{}/v1/projects/ours/locations/global-other/endpoints/openapi",
        vertex.uri()
    );
    for (base_url, key) in [
        (ours.clone(), None),
        (theirs, None),
        (sibling, None),
        (elsewhere.uri(), None),
        (ours, Some("k3y")),
    ] {
        utopia_llm::LlmClient::for_chat(&base_url, key, "m")
            .chat(&ask)
            .await
            .unwrap();
    }
    utopia_llm::LlmClient::for_embeddings(
        &format!("{}/v1/projects/ours/locations/global", vertex.uri()),
        None,
        "google/gemini-embedding-001",
    )
    .embed(&["hello".to_string()])
    .await
    .ok();
    let received = vertex.received_requests().await.unwrap();
    let (chats, embedding) = received.split_at(received.len() - 1);
    let authorizations = |requests: &[wiremock::Request]| -> Vec<Option<String>> {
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
            authorizations(chats),
            authorizations(&elsewhere.received_requests().await.unwrap()),
            embedding[0].url.path().to_string(),
            authorizations(embedding),
        ),
        (
            vec![
                Some("Bearer ya29.from-metadata".to_string()),
                None,
                None,
                Some("Bearer k3y".to_string())
            ],
            vec![None],
            "/v1/projects/ours/locations/global/publishers/google/models/gemini-embedding-001:predict"
                .to_string(),
            vec![Some("Bearer ya29.from-metadata".to_string())],
        )
    );
}
