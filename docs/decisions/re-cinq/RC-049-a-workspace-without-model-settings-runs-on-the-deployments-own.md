# RC-049 · A workspace without model settings runs on the deployment's own

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

A workspace calls a model only after an admin has typed an endpoint, an API key and a model name into its settings page. On
the internal cluster that key is a Gemini API key created in re-cinq/infrastructure: a person copies it out of Terraform
state and pastes it into each workspace. A new workspace cannot chat or embed until someone does that, and replacing the key
means pasting it everywhere again.

The cluster's pods can have a Google identity of their own (GKE Workload Identity), and Vertex AI accepts it with no key.
Measured against Vertex in `re-cinq-internal` on 9 Dec 2026:

- Chat answers on the OpenAI-compatible path Utopia already speaks (`…/endpoints/openapi/chat/completions`).
- Embeddings do not: the same path's `/embeddings` answered 500 in `global` and `europe-west1`, and "model not found" in
  `us-central1`. Vertex's own method, `…/publishers/google/models/gemini-embedding-001:predict`, answered with 3072
  dimensions in all three, and took up to 250 texts in one request (300 was refused). Utopia embeds 16 at a time.

## Decision

**A model client may call as the pod's Google identity.** It asks the metadata server for an access token and sends it as
the Bearer value. ([validated by a_client_with_a_google_identity_sends_the_metadata_servers_token_as_bearer](crates/utopia-llm/src/lib.rs#L2620))
The token is held for the process and shared by every client, since the embedder builds a client per document,
([validated by two_clients_sharing_a_google_identity_fetch_its_3599_second_token_once](crates/utopia-llm/src/lib.rs#L2654))
and it is fetched again one minute before it expires. ([validated by a_google_identity_token_with_30_seconds_left_is_fetched_again_for_the_next_request](crates/utopia-llm/src/lib.rs#L2691))
The metadata server gets three seconds to answer; when it stalls or answers without a token, the call fails and nothing is
sent to the model.
([validated by a_google_identity_chat_fails_within_6_seconds_when_the_metadata_server_stalls_30](crates/utopia-llm/src/lib.rs#L2768),
[validated by a_google_identity_chat_fails_without_calling_the_model_when_the_metadata_reply_has_no_access_token](crates/utopia-llm/src/lib.rs#L2813))
No caller waits for another's fetch, so calls made together all fail within those three seconds instead of one after another.
([validated by two_chats_sharing_a_google_identity_both_fail_within_5_seconds_when_the_metadata_server_stalls_30](crates/utopia-llm/src/lib.rs#L2918))

**Such a client embeds through Vertex's own `:predict` method.** The model is named as Vertex's chat names it,
`publisher/model`. ([validated by a_google_identity_client_embeds_hello_and_world_through_vertex_predict_in_order](crates/utopia-llm/src/lib.rs#L2727))
A model named without its publisher is refused, and so is a name that could change the request path, since the token goes
wherever that path leads.
([validated by a_google_identity_embedding_of_gemini_embedding_001_without_publisher_is_refused](crates/utopia-llm/src/lib.rs#L2850),
[validated by a_google_identity_embedding_of_a_model_climbing_out_of_the_path_is_refused_unsent](crates/utopia-llm/src/lib.rs#L2878))
A reply with fewer vectors than texts is refused.
([validated by a_google_identity_embedding_of_hello_and_world_is_refused_when_vertex_predicts_one](crates/utopia-llm/src/lib.rs#L2960))

**The deployment names the one base URL that is called this way, in `UTOPIA_GOOGLE_IDENTITY_FOR`.** Only a client with no key of
its own, for an endpoint at that URL or on a path under it, carries the token. A keyless endpoint anywhere else stays keyless,
another project or endpoint on the same host included, and a workspace's own key wins, so the pod's token never reaches an
address typed into a settings page.
([validated by only_a_keyless_client_under_the_named_base_url_carries_the_metadata_servers_token](crates/utopia-llm/tests/google_identity_env.rs#L5))
It is one setting for the process, like the key headers, because the identity belongs to the deployment. The metadata server
is found through `GCE_METADATA_HOST`, as Google's libraries find it.

**`UTOPIA_DEFAULT_CHAT_BASE_URL`, `UTOPIA_DEFAULT_CHAT_MODEL`, `UTOPIA_DEFAULT_EMBED_BASE_URL`, `UTOPIA_DEFAULT_EMBED_MODEL`
and `UTOPIA_DEFAULT_EMBED_DIM` are the models a workspace runs with when it has none of its own.**
([validated by the_default_chat_and_embedding_variables_become_the_gemini_model_defaults_with_3072_dimensions](crates/utopia-core/src/config.rs#L249))
They carry no key. ([validated by a_workspace_with_no_settings_runs_with_the_default_gemini_3_flash_and_gemini_embedding_001](crates/utopia-core/src/models.rs#L1981))

**Chat and embeddings fall back separately, each as a whole.** A workspace that set its own chat endpoint and model keeps
them and its key, and still embeds with the default if it set no embedding model. When a default applies, a key the
workspace left behind for that group is not sent.
([validated by a_workspace_on_its_own_deepseek_flash_keeps_its_key_and_embeds_with_the_default_gemini_embedding_001](crates/utopia-core/src/models.rs#L2012))
The same holds the other way round: a workspace's own embedding endpoint, key, model and dimension are kept.
([validated by a_workspace_with_its_own_embedding_endpoint_keeps_it_and_chats_with_the_default_gemini_3_flash](crates/utopia-core/src/models.rs#L2150))
A group the workspace typed only half of, a base URL without a model, is replaced by the default whole.
([validated by a_half_typed_chat_base_url_and_key_are_replaced_by_the_default_chat_model_and_lose_the_key](crates/utopia-core/src/models.rs#L2121),
[validated by a_half_typed_embedding_base_url_and_key_without_a_model_are_replaced_by_the_default_gemini_embedding_001_and_lose_the_key](crates/utopia-core/src/models.rs#L2188))
A deployment may set the chat default alone; a workspace then has no embedding model until it sets one.
([validated by with_only_chat_defaults_a_workspace_with_no_settings_chats_with_gemini_3_flash_and_has_no_embeddings](crates/utopia-core/src/models.rs#L2220))

**A deployment that sets no defaults behaves as before.** A workspace with no settings has none,
([validated by without_defaults_a_workspace_with_no_settings_has_none](crates/utopia-core/src/models.rs#L2248))
and a half-typed endpoint is returned as typed. ([validated by without_defaults_a_half_typed_deepseek_endpoint_keeps_its_url_and_key](crates/utopia-core/src/models.rs#L2255))

**The defaults are applied where a workspace's settings are read, not copied into its row.** Every caller of
`settings::get` gets them, a base of such a workspace counts as ready to chat,
([validated by a_workspace_with_no_settings_row_reads_the_default_gemini_models_and_its_base_is_ready_to_chat](crates/utopia-store/tests/a_workspace_without_settings_reads_the_deployments_defaults.rs#L61))
and changing a default later reaches every workspace that has none of its own.

**The settings page shows a workspace's own fields, and the defaults beside them.**
([validated by a_workspace_with_no_settings_is_shown_only_the_default_gemini_models](crates/utopia-server/src/api/settings_routes.rs#L670))
Only a complete default group is shown.
([validated by a_workspace_on_its_own_chat_is_shown_its_fields_and_only_the_chat_defaults_when_the_embedding_default_has_no_model](crates/utopia-server/src/api/settings_routes.rs#L723))
A card the workspace has not filled says it is using the deployment default and names the model; its inputs stay empty, so
saving it stores no model for that card.
([validated by leaves the chat and embedding inputs empty for a view holding only deployment defaults](web/src/pages/modelSettingsDraft.test.ts#L117)) A card with only a base URL or only a model saved says so too, since it runs on the default.
([validated by returns the Gemini 3 Flash default for a chat card with only its own base URL saved](web/src/pages/modelSettingsDraft.test.ts#L51),
[validated by returns the Gemini 3 Flash default for a chat card with only its own deepseek-flash model saved](web/src/pages/modelSettingsDraft.test.ts#L66)) ([validated by returns the Gemini 3 Flash default for a chat card with no settings of its own](web/src/pages/modelSettingsDraft.test.ts#L24))

**`UTOPIA_LOCK_MODEL_DEFAULTS` makes the defaults the only models.** It is off unless set.
([validated by lock_model_defaults_true_locks_the_gemini_model_defaults](crates/utopia-core/src/config.rs#L286))
With it on, a complete default group replaces what a workspace saved for that group, and the workspace's key is not sent.
The reasoning effort stays the workspace's.
([validated by locked_defaults_replace_a_workspaces_own_deepseek_flash_with_gemini_3_flash_and_drop_its_key](crates/utopia-core/src/models.rs#L2051),
[validated by locked_defaults_replace_a_workspaces_own_bge_m3_with_gemini_embedding_001_at_3072_and_drop_its_key](crates/utopia-core/src/models.rs#L2086))
A group whose default is incomplete is not locked, and falls back as before.

**A locked group cannot be saved from the settings page.** A request that names a base URL, a model or a key for it is
refused with `model_settings_locked`.
([validated by a_request_naming_deepseek_flash_is_refused_under_locked_gemini_defaults](crates/utopia-server/src/api/settings_routes.rs#L795))
The row keeps what the workspace had saved for that group, so turning the lock off gives the workspace its own models back.
([validated by saving_bge_m3_under_a_locked_chat_default_keeps_the_rows_own_deepseek_flash](crates/utopia-server/src/api/settings_routes.rs#L830))
The page is told the defaults are locked,
([validated by a_workspace_with_no_settings_is_shown_the_locked_default_gemini_models](crates/utopia-server/src/api/settings_routes.rs#L696))
shows the deployment's base URL and model in disabled inputs with no key field, and sends nothing for a locked group when
the other card is saved.
([validated by returns the locked Gemini 3 Flash default for a chat card with its own deepseek-flash saved](web/src/pages/modelSettingsDraft.test.ts#L81),
[validated by sends an empty chat group when the embed card saves under a locked Gemini 3 Flash default](web/src/pages/modelSettingsDraft.test.ts#L189))
The disabled inputs themselves have no test; the page has no component harness.

**Saving a card keeps the embedding dimension.** The page used to leave it out, and the row lost it on every save. The
dimension is sent back with the saved model and dropped when the model changes, since it belonged to the old one.
([validated by keeps the saved bge-m3 dimension 1024 when the chat card saves deepseek-flash](web/src/pages/modelSettingsDraft.test.ts#L140),
[validated by drops the bge-m3 dimension 1024 when the embed card saves nomic-embed-text](web/src/pages/modelSettingsDraft.test.ts#L165))

**The chart gives the pod the identity and the way to it.** `googleServiceAccount` annotates a ServiceAccount the pod runs
as, and opens egress to the metadata server, which the policy otherwise fences off with the rest of `169.254.0.0/16`.
(validated by the chart checks in `.github/workflows/checks.yml`)

## Consequences

- On the internal cluster a new workspace chats and embeds with no key and nothing typed. The Google service account and its
  Vertex AI role are in re-cinq/infrastructure, `projects/internal/utopia.tf`.
- A workspace that already has a pasted key keeps using it until its chat and embedding settings are cleared. Clearing them
  is the cutover, one workspace at a time.
- The default embedding model must be the one a workspace's vectors were made with. Moving a workspace from another embedding
  model to the default means embedding its documents again; nothing here does that.
- Turning the lock on moves every workspace to the default embedding model at once, a workspace with its own embedding
  model included. Its vectors were made with the old model and are not made again, so the lock belongs on a deployment
  whose workspaces already embed with the default.
- Saving an embedding model on the settings page starts the ontology index early. A workspace on the default never saves one,
  so its index starts at the first extraction instead, which is the existing fallback.
- Any workspace without a key of its own spends the deployment's Vertex quota and budget. There is no limit per workspace
  beyond the concurrency limit per model.
- The route to the metadata server is written from GKE's documented addresses (`169.254.169.254:80`, and
  `169.254.169.252:988` under Dataplane V2). It is proven only on a cluster.
- Speech-to-text and document reading keep their own settings; they have no default.
