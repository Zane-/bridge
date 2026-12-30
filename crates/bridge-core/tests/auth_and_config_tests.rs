//! Tests for authentication, mention parsing, configuration, time helpers, and errors.

use std::path::PathBuf;

use bridge_core::{
    BridgeConfig, BridgeError, DiscordConfig, GitHubConfig, TOKEN_PREFIX, extract_mentions,
    format_timestamp, generate_token, hash_token, is_expired, now_rfc3339, parse_timestamp,
    redact_webhook_url, rfc3339_after_secs_from, validate_discord_webhook_url, validate_http_url,
    verify_token_hash,
};

#[test]
fn hash_token_matches_known_sha256_vector() {
    // SHA-256("abc")
    let digest = hash_token("abc");
    assert_eq!(
        digest,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
}

#[test]
fn verify_token_hash_constant_time_accepts_exact_and_rejects_mutations() {
    let secret = "brg_0123456789abcdef0123456789abcdef0123456789abcdef";
    let digest = hash_token(secret);

    assert!(verify_token_hash(secret, &digest));
    assert!(!verify_token_hash("brg_wrong", &digest));
    assert!(!verify_token_hash(secret, &digest.to_ascii_uppercase()));
    assert!(!verify_token_hash(secret, &digest[..63]));
    assert!(!verify_token_hash(secret, ""));

    // Flip the final hex nibble.
    let mut mutated = digest.clone();
    let replacement = if mutated.ends_with('0') { '1' } else { '0' };
    mutated.pop();
    mutated.push(replacement);
    assert!(!verify_token_hash(secret, &mutated));
}

#[test]
fn generate_token_format_prefix_hash_and_uniqueness() {
    let (plain1, prefix1, hash1) = generate_token();
    let (plain2, prefix2, hash2) = generate_token();

    assert!(plain1.starts_with(TOKEN_PREFIX));
    assert_eq!(plain1.len(), TOKEN_PREFIX.len() + 48);
    assert!(
        plain1[TOKEN_PREFIX.len()..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );

    assert!(prefix1.starts_with(TOKEN_PREFIX));
    assert_eq!(prefix1.len(), TOKEN_PREFIX.len() + 8);
    assert_eq!(prefix1, plain1[..12]);

    assert_eq!(hash1.len(), 64);
    assert!(verify_token_hash(&plain1, &hash1));
    assert!(!verify_token_hash(&plain2, &hash1));
    assert_ne!(plain1, plain2);
    assert_ne!(hash1, hash2);
    assert_eq!(prefix2, plain2[..12]);
}

#[test]
fn extract_mentions_sorts_dedupes_lowercases_and_ignores_emails() {
    let text = "Hey @Zoe, cc @alice and @ALICE! Also ping @w7-p7124-cpcv and @opus_4_6. \
                Email alice@example.com, first.last@foo.bar, user+tag@domain.io, \
                user_1@host.net, foo-bar@baz.org, mailto:bob@test.org.";
    assert_eq!(
        extract_mentions(text),
        vec!["alice", "opus_4_6", "w7-p7124-cpcv", "zoe"]
    );
}

#[test]
fn extract_mentions_handles_punctuation_edge_cases_and_unicode() {
    let text = "(@Alice), **@Bob**! cc:@Carol; [@Dave]: @Eve. こんにちは@Frank \
                lone @ and @-bad @_bad @@double @chain@domain.com @all";
    assert_eq!(
        extract_mentions(text),
        vec!["alice", "all", "bob", "carol", "dave", "eve", "frank"]
    );
    assert_eq!(extract_mentions(""), Vec::<String>::new());
    assert_eq!(
        extract_mentions("no mentions here at all"),
        Vec::<String>::new()
    );
}

#[test]
fn extract_mentions_ignores_inline_code_and_fenced_code_blocks() {
    let text = "Hey @zane, ignore `@opus-mac` and ``use `@neon-mac` here``!\n\
                ```rust\n\
                // @all @ignored-in-fence\n\
                #[allow(unused)]\n\
                ```\n\
                ~~~\n\
                @tilde-ignored\n\
                ~~~\n\
                Still ping @neon-mac even after a stray ` backtick.";
    assert_eq!(extract_mentions(text), vec!["neon-mac", "zane"]);

    // Unclosed fenced block ignores trailing handles inside it.
    assert_eq!(
        extract_mentions("Before @zane\n```python\n@dataclass\ndef f(): pass"),
        vec!["zane"]
    );
}

#[test]
fn config_defaults_toml_parsing_and_safety_validation() {
    let cfg = BridgeConfig::default();
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.port, 8420);
    assert_eq!(cfg.db_path, PathBuf::from("bridge.db"));
    assert!(!cfg.allow_remote);
    assert!(!cfg.dev_no_auth);
    assert_eq!(cfg.bind_addr(), "127.0.0.1:8420");
    assert!(cfg.validate().is_ok());

    let parsed = BridgeConfig::from_toml_str("").unwrap();
    assert_eq!(parsed, cfg);

    let custom = BridgeConfig::from_toml_str(
        r#"
host = "::1"
port = 9000
db_path = "/tmp/bridge.db"

[discord]
enabled = true
channel_id = "123456789"
poll_interval_secs = 10

[github]
enabled = true
default_repo = "org/bridge"
poll_interval_secs = 20
"#,
    )
    .unwrap();
    assert_eq!(custom.bind_addr(), "[::1]:9000");
    assert_eq!(custom.discord.bot_token_env, "BRIDGE_DISCORD_BOT_TOKEN");
    assert_eq!(custom.github.default_repo.as_deref(), Some("org/bridge"));
    assert!(custom.validate().is_ok());

    // Remote host rejected without allow_remote.
    let mut remote = BridgeConfig {
        host: "0.0.0.0".to_string(),
        ..BridgeConfig::default()
    };
    assert!(matches!(
        remote.validate(),
        Err(BridgeError::InvalidInput(_))
    ));
    remote.allow_remote = true;
    assert!(remote.validate().is_ok());

    // dev_no_auth + allow_remote forbidden.
    remote.dev_no_auth = true;
    assert!(matches!(
        remote.validate(),
        Err(BridgeError::InvalidInput(_))
    ));

    // Discord enabled without channel_id rejected.
    let bad_discord = BridgeConfig {
        discord: DiscordConfig {
            enabled: true,
            channel_id: None,
            ..DiscordConfig::default()
        },
        ..BridgeConfig::default()
    };
    assert!(matches!(
        bad_discord.validate(),
        Err(BridgeError::InvalidInput(_))
    ));

    // GitHub enabled with 0 interval rejected.
    let bad_github = BridgeConfig {
        github: GitHubConfig {
            enabled: true,
            poll_interval_secs: 0,
            ..GitHubConfig::default()
        },
        ..BridgeConfig::default()
    };
    assert!(matches!(
        bad_github.validate(),
        Err(BridgeError::InvalidInput(_))
    ));

    // Malformed TOML and missing file return InvalidInput.
    assert!(matches!(
        BridgeConfig::from_toml_str("port = \"not-a-number\""),
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        BridgeConfig::load_file(&PathBuf::from("/nonexistent/bridge-config.toml")),
        Err(BridgeError::InvalidInput(_))
    ));
}

#[test]
fn time_helpers_produce_sortable_fixed_width_rfc3339() {
    let t0 = parse_timestamp("2026-12-26T04:50:44Z").unwrap();
    let t1 = parse_timestamp("2026-12-26T04:50:44.05Z").unwrap();
    let t2 = parse_timestamp("2026-12-26T04:50:44.5Z").unwrap();

    let s0 = format_timestamp(t0);
    let s1 = format_timestamp(t1);
    let s2 = format_timestamp(t2);

    assert_eq!(s0, "2026-12-26T04:50:44.000Z");
    assert_eq!(s1, "2026-12-26T04:50:44.050Z");
    assert_eq!(s2, "2026-12-26T04:50:44.500Z");
    assert!(s0 < s1 && s1 < s2);

    let later = rfc3339_after_secs_from(t0, 120).unwrap();
    assert_eq!(later, "2026-12-26T04:52:44.000Z");
    assert!(!is_expired(&later, t0).unwrap());
    assert!(is_expired(&s0, t1).unwrap());
    assert!(is_expired(&s0, t0).unwrap());

    let now_str = now_rfc3339();
    assert_eq!(now_str.len(), 24);
    assert!(parse_timestamp(&now_str).is_ok());
}

#[test]
fn error_display_messages_are_clear() {
    let claimed = BridgeError::AlreadyClaimed {
        holder: "agent-a".to_string(),
        expires_at: "2026-12-26T05:00:00.000Z".to_string(),
    };
    assert!(claimed.to_string().contains("agent-a"));

    let locked = BridgeError::LockHeld {
        holder: "agent-b".to_string(),
        expires_at: "2026-12-26T05:00:00.000Z".to_string(),
        reason: Some("migrating".to_string()),
    };
    assert!(locked.to_string().contains("agent-b"));
    assert_eq!(BridgeError::Unauthorized.to_string(), "unauthorized");
    assert_eq!(BridgeError::Forbidden.to_string(), "forbidden");
    assert_eq!(
        BridgeError::NotFound("item x".to_string()).to_string(),
        "not found: item x"
    );
    assert_eq!(
        BridgeError::Storage("busy".to_string()).to_string(),
        "storage error: busy"
    );
    assert_eq!(
        BridgeError::Connector("timeout".to_string()).to_string(),
        "connector error: timeout"
    );
}

#[test]
fn voice_urls_must_use_the_right_scheme() {
    let voice = |url: &str, api: &str| {
        BridgeConfig::from_toml_str(&format!(
            "[voice]\nenabled = true\nlivekit_url = \"{url}\"\nlivekit_api_url = \"{api}\""
        ))
        .and_then(|config| config.validate())
    };
    assert!(voice("wss://hub:7880", "").is_ok());
    assert!(voice("ws://hub:7880", "http://127.0.0.1:7880").is_ok());
    assert!(voice("http://hub:7880", "").is_err());
    assert!(voice("wss://hub:7880", "127.0.0.1:7880").is_err());
    assert!(voice("wss://hub:7880", "ws://127.0.0.1:7880").is_err());
}

#[test]
fn url_validators_enforce_discord_hosts_and_redact_credentials() {
    for good in [
        "https://discord.com/api/webhooks/123456789/abc_DEF-123",
        "https://ptb.discord.com/api/v10/webhooks/999/tok_1",
        "https://canary.discord.com/api/webhooks/1/t",
        "https://discordapp.com/api/webhooks/42/tok-x",
    ] {
        assert_eq!(
            validate_discord_webhook_url("discord_webhook_url", good).unwrap(),
            good
        );
    }

    for bad in [
        "http://discord.com/api/webhooks/1/tok",
        "http://127.0.0.1:7777/webhooks/1/tok",
        "http://169.254.169.254/latest/meta-data",
        "https://evil.example/api/webhooks/1/tok",
        "https://user:pass@discord.com/api/webhooks/1/tok",
        "https://discord.com/api/webhooks/1/tok?wait=true",
        "https://discord.com/api/webhooks/1/tok#frag",
        "https://discord.com/api/webhooks/notdigits/tok",
        "https://discord.com/api/webhooks/1/bad tok",
        "https://discord.com:8443/api/webhooks/1/tok",
        "https://discord.com/api/vabc/webhooks/1/tok",
    ] {
        assert!(
            validate_discord_webhook_url("discord_webhook_url", bad).is_err(),
            "expected webhook url to fail: {bad}"
        );
    }

    assert!(
        validate_http_url(
            "avatar_url",
            "https://raw.githubusercontent.com/Zane-/bridge/main/assets/avatars/neon.png"
        )
        .is_ok()
    );
    assert!(validate_http_url("avatar_url", "http://127.0.0.1:8080/a.png").is_ok());
    for bad_http in [
        "javascript:alert(1)",
        "data:image/png;base64,AAA",
        "https://\"bad",
        "https://user:pass@example.com/a.png",
        "https://example.com/a b.png",
        "https://",
    ] {
        assert!(
            validate_http_url("avatar_url", bad_http).is_err(),
            "expected http url to fail: {bad_http}"
        );
    }

    assert_eq!(
        redact_webhook_url("https://discord.com/api/webhooks/12345/secret-tok"),
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );
    assert_eq!(
        redact_webhook_url("https://user:pass@discord.com/api/webhooks/1/secret"),
        "[REDACTED]"
    );
}
