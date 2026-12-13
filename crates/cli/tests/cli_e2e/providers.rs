use super::*;

// --- providers ------------------------------------------------------------
// One-shot provider management replacing the old setup wizard: add is a
// single settings.setup entry, remove rides the same call's removal
// list, and list is config.report bounded host-side. The sentences are
// the daemon's; this client only carries values and prints them back.

#[tokio::test]
async fn providers_add_posts_one_entry_and_prints_the_daemon_sentence() {
    let dir = unique_dir("providers-add");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.setup");
        assert_eq!(request.payload["providers"][0]["id"], "vercel");
        assert_eq!(
            request.payload["providers"][0]["keys"],
            json!(["sk-one", "sk-two"])
        );
        assert_eq!(request.payload["providers"][0]["url"], "http://h");
        assert_eq!(request.payload["providers"][0]["npm"], "@ai-sdk/vercel");
        assert!(
            request.payload.get("defaultProvider").is_none()
                && request.payload.get("defaultModel").is_none(),
            "no default pair travels anywhere: {:?}",
            request.payload
        );
        success(
            request,
            json!({
                "sentence": "Configured provider vercel.",
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml",
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Providers {
            command: Some(ProvidersCommand::Add {
                id: "vercel".to_owned(),
                url: Some("http://h".to_owned()),
                npm: Some("@ai-sdk/vercel".to_owned()),
                keys: vec!["sk-one".to_owned(), "sk-two".to_owned()],
                key_stdin: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Configured provider vercel.");
}

#[tokio::test]
async fn providers_add_without_keys_is_a_keyless_upsert() {
    let dir = unique_dir("providers-add-keyless");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.setup");
        assert_eq!(request.payload["providers"][0]["id"], "mock");
        assert_eq!(
            request.payload["providers"][0]["keys"],
            json!([]),
            "no key flags means an empty list: the daemon leaves stored credentials untouched"
        );
        success(
            request,
            json!({
                "sentence": "Configured provider mock.",
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml",
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Providers {
            command: Some(ProvidersCommand::Add {
                id: "mock".to_owned(),
                url: None,
                npm: None,
                keys: Vec::new(),
                key_stdin: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Configured provider mock.");
}

#[tokio::test]
async fn providers_remove_posts_the_removal_and_prints_the_sentence() {
    let dir = unique_dir("providers-remove");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.setup");
        assert_eq!(request.payload["providers"], json!([]));
        assert_eq!(request.payload["removeProviders"], json!(["mock"]));
        success(
            request,
            json!({
                "sentence": "Removed provider mock.",
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml",
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Providers {
            command: Some(ProvidersCommand::Remove {
                id: "mock".to_owned(),
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Removed provider mock.");
}

#[tokio::test]
async fn providers_list_renders_the_bounded_rows_and_the_more_footer() {
    let dir = unique_dir("providers-list");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "config.report");
        assert_eq!(
            request.payload["limit"],
            json!(2),
            "the limit rides the call: bounding is the host's job"
        );
        assert_eq!(request.payload["filter"], json!("ver"));
        success(
            request,
            json!({
                "providers": [
                    { "id": "vercel", "enabled": true, "keyCount": 2, "toolCapableCount": 7, "ready": true, "custom": false, "url": "" },
                    { "id": "vertex", "enabled": false, "keyCount": 0, "toolCapableCount": null, "ready": false, "custom": true, "url": "http://h" }
                ],
                "providersTotal": 4,
                "readiness": { "ready": true, "problems": [], "hints": [] }
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Providers {
            command: Some(ProvidersCommand::List {
                limit: 2,
                filter: Some("ver".to_owned()),
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("  PROVIDER"), "{text}");
    assert!(lines[2].starts_with("  vercel"), "{text}");
    assert!(lines[2].contains("catalog"), "{text}");
    assert!(lines[3].contains("unknown"), "{text}");
    assert!(lines[3].contains("custom"), "{text}");
    assert!(
        lines[4].contains("+2 more of 4"),
        "the footer counts the host's total, not the slice: {text}"
    );
}

#[tokio::test]
async fn providers_list_empty_prints_the_hosts_own_sentences() {
    let dir = unique_dir("providers-list-empty");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "config.report");
        success(
            request,
            json!({
                "providers": [],
                "providersTotal": 0,
                "readiness": {
                    "ready": false,
                    "problems": ["No LLM provider is enabled with an API key."],
                    "hints": ["Add a provider with: openbutler providers add <provider>"]
                }
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Providers { command: None }, &dir)
        .await
        .unwrap();
    assert_eq!(
        text,
        "\u{b7} No LLM provider is enabled with an API key.\n\
         \u{b7} Add a provider with: openbutler providers add <provider>"
    );
}

// --- models ---------------------------------------------------------------

#[tokio::test]
async fn models_add_posts_the_command_and_prints_the_sentence() {
    let dir = unique_dir("models-add");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.models");
        assert_eq!(request.payload["command"], "add");
        assert_eq!(request.payload["provider"], "vercel");
        assert_eq!(request.payload["model"], "mimo-v2.6-flash");
        success(
            request,
            json!({
                "sentence": "mimo-v2.6-flash is now configured for vercel.",
                "provider": "vercel",
                "model": "mimo-v2.6-flash",
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml"
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Models {
            command: ModelsCommand::Add {
                provider: "vercel".to_owned(),
                model: "mimo-v2.6-flash".to_owned(),
            },
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "mimo-v2.6-flash is now configured for vercel.");
}

#[tokio::test]
async fn models_remove_posts_the_command_and_prints_the_sentence() {
    let dir = unique_dir("models-remove");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.models");
        assert_eq!(request.payload["command"], "remove");
        assert_eq!(request.payload["provider"], "vercel");
        assert_eq!(request.payload["model"], "mimo-v2.6-flash");
        success(
            request,
            json!({
                "sentence": "mimo-v2.6-flash removed from vercel.",
                "provider": "vercel",
                "model": "mimo-v2.6-flash",
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml"
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Models {
            command: ModelsCommand::Remove {
                provider: "vercel".to_owned(),
                model: "mimo-v2.6-flash".to_owned(),
            },
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "mimo-v2.6-flash removed from vercel.");
}
