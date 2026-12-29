#![allow(
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use super::*;
use crate::{AgentRole, CreateAttachment, MessageSource, PostMessage, UpdateItem};

// Every credential here is made up. The ones with a known shape are put together at run time, so
// that no scanner takes this file for a leak.
fn made_up(prefix: &str, rest: &str) -> String {
    format!("{prefix}{rest}")
}

/// Text around a credential, with `{}` where it goes, and the credential.
fn credentials() -> Vec<(&'static str, String)> {
    let random = "q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE";
    vec![
        (
            "pushed with {} earlier",
            made_up("gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"),
        ),
        (
            "remote uses `{}`",
            made_up("github_", "pat_11AB2CD3E0q7Zt2LmX9vKc_4RwB8nYp5HsD3fGj6TaE"),
        ),
        (
            "+{}",
            made_up("gh", "s_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"),
        ),
        (
            "key {} works",
            made_up("sk-", "ant-api03-q7Zt2LmX9vKc4RwB8nYp-5HsD3fGj6TaE_AA"),
        ),
        (
            "key {} works",
            made_up("sk-", "proj-q7Zt2LmX9vKc4RwB8nYp5HsD3fGj"),
        ),
        (
            "stripe {}.",
            made_up("sk_", "live_q7Zt2LmX9vKc4RwB8nYp5HsD"),
        ),
        (
            "slack ({})",
            made_up("xo", "xb-2048-4096-q7Zt2LmX9vKc4RwB8nYp5HsD"),
        ),
        (
            "hub token {}",
            made_up("br", "g_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE"),
        ),
        ("aws {}", made_up("AK", "IAQ7ZT2LMX9VKC4RWB")),
        (
            "maps {}",
            made_up("AI", "zaSyq7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE"),
        ),
        (
            "npm {}",
            made_up("np", "m_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"),
        ),
        (
            "jwt {} here",
            made_up(
                "ey",
                "JhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.q7Zt2LmX9vKc4RwB8nYp5HsD3fGj",
            ),
        ),
        ("a bare {} word", random.to_string()),
        ("Authorization: Bearer {}", "q7Zt2LmX9vKc".to_string()),
        (
            "curl -H 'Authorization: Basic {}' x",
            "dXNlcjpwYXNzd29yZA==".to_string(),
        ),
        ("GITHUB_TOKEN={}", "q7Zt2LmX".to_string()),
        ("password={}", "correcthorse".to_string()),
        ("DB_PASSWORD=\"{}\"", "p@ss%w0rd!x".to_string()),
        ("password: {}", "hunter2".to_string()),
        ("password: {}", "MyPassword12".to_string()),
        ("password: {}", "Tr0ub4dor&3xyz".to_string()),
        ("API_KEY=\"{}\"", "supersecretvalue".to_string()),
        ("stripe {}", made_up("sk_", "live_qwertyuiopasdfghjklzxcvb")),
        ("key {}", "0123456789ABCDEF0123456789ABCDEF".to_string()),
        ("**Password**: {}", "hunter2hunter2".to_string()),
        ("{\"api_key\": \"{}\"}", "q7Zt2LmX9v".to_string()),
        (
            "{\\\"client_secret\\\":\\\"{}\\\"}",
            "q7Zt2LmX9v".to_string(),
        ),
        ("api-key = '{}'", "q7Zt2LmX9v".to_string()),
        ("run --token {} --yes", "q7Zt2LmX9v".to_string()),
        (
            "AWS_SECRET_ACCESS_KEY={}",
            "q7Zt2LmX/vKc4RwB8nYp+HsD3fGj6TaE1uWoAb3d".to_string(),
        ),
        (
            "curl https://x.test/api?token={}&page=2",
            "hunter2hunter2".to_string(),
        ),
        (
            "postgres://bridge:{}@db.test:5432/hub",
            "s3cr!t".to_string(),
        ),
        (
            "https://hooks.slack.com/services/{}",
            "T0AB1CD2E/B0AB1CD2E/q7Zt2LmX9vKc4RwB8nYp5HsD".to_string(),
        ),
        (
            "https://discord.com/api/webhooks/123456789012345678/{}",
            "q7Zt2LmX9vKc-4RwB8nYp_5HsD3fGj6TaE".to_string(),
        ),
        (
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\ndone",
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nBKcwggSjAgEAAoIBAQC7".to_string(),
        ),
        (
            "cut off: -----BEGIN RSA PRIVATE KEY-----{} and more prose",
            "\\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\\nBKcwggSjAgEAAoIBAQC7".to_string(),
        ),
    ]
}

/// Text that has to come through unchanged.
const ORDINARY: &[&str] = &[
    "fixed in e30bf3dee584d768cddd6ee061242dce91e6537d and 3b981bc",
    "tree E30BF3DEE584D768CDDD6EE061242DCE91E6537D",
    "digest sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "\"integrity\": \"sha512-q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWoAb3dq7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE==\"",
    "item 584a4e8e-7eae-477d-aa7f-b28e298c2cd9, approval apr-584a4e8e-7eae-477d-aa7f-b28e298c2cd9",
    "[log.txt](/api/attachments/4385a6ca-3595-4c64-817b-7b8e01428fee)",
    "https://claude.ai/code/session_01PhAZsFMVjbfM8Zq2GzWewz",
    "session_01PhAZsFMVjbfM8Zq2GzWewz",
    "https://docs.google.com/document/d/1q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWoAb3dE/edit",
    "see crates/bridge-core/src/masking.rs:120 and app/src/components/mention-composer.tsx",
    "test parsesSha256ChecksumsFromLockfiles passes",
    "a_turn_that_fails_is_retried_2_times_with_backoff_and_a_cap passes",
    "branch bridge/opus-mac/sharp-edges-1, model claude-opus-5-6",
    "fail-closed bearer authentication, bearer authorization",
    "max_tokens: 4096, input_tokens=120000",
    "the token: it expires after 30 days",
    "token: expires-in-30-days",
    "secret: argon2id",
    "password: none, token=null, password=password",
    "let token = self.tokens[0]; let secret = read_secret(1);",
    "export TOKEN=$GITHUB_TOKEN2 and --token ${HUB_TOKEN1}",
    "postgres://bridge:$DB_PASS1@db.test/hub",
    "postgres://bridge:<password1>@db.test/hub",
    ".sk-loading-spinner-2 { } npm_config_user_agent2 hf_hub_download2",
    "ASIAPACIFICREGIONS",
    "fn sk_test_harness_setup_with_fixtures() {}",
    "if token==\"\" { } if token==None: pass; password==\"hunter22\" secret===x1y2z3w4",
    "let api_key = config.apiKeyV2; password = user.password_v2; token = user1Token",
    "token: TokenType2::Bearer",
    "https://example.com,12:30,bob@example.com",
    "| http://localhost:3000|alice@x.com |",
    "ping @neon-mac about PR #165 at 2026-12-29T06:54:44Z",
    "naïve café 日本語 — “quotes” ✓",
];

#[test]
fn masks_every_credential_and_keeps_the_text_around_it() {
    for (around, credential) in credentials() {
        let text = around.replace("{}", &credential);
        let masked = redact_secrets(&text);
        for piece in credential.split(['\n', '.', '/']).filter(|p| p.len() >= 6) {
            // The kind of token stays readable.
            let tail = &piece[piece.len() / 2..];
            assert!(!masked.contains(tail), "{text:?} became {masked:?}");
        }
        assert!(masked.contains(REDACTED), "{text:?} became {masked:?}");
        let (before, after) = around.split_once("{}").unwrap();
        assert!(masked.starts_with(before), "{text:?} became {masked:?}");
        assert!(masked.ends_with(after), "{text:?} became {masked:?}");
    }
}

#[test]
fn leaves_ordinary_text_alone() {
    for text in ORDINARY {
        assert_eq!(&redact_secrets(text), text);
        assert_eq!(&redact_known_credentials(text), text);
    }
}

#[test]
fn masking_twice_changes_nothing() {
    for (around, credential) in credentials() {
        let once = redact_secrets(&around.replace("{}", &credential));
        assert_eq!(redact_secrets(&once), once);
    }
}

#[test]
fn a_file_keeps_everything_but_unmistakable_credentials() {
    let page = "<script>const token=e.token,p={password:t1.value};f(\"q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE\")</script>\
                <img src=\"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ/AAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==\">";
    let github = made_up("gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo");
    let upload = |data: Vec<u8>| CreateAttachment {
        project_slug: "p".into(),
        uploader_id: "agent".into(),
        filename: "report.html".into(),
        content_type: "text/html".into(),
        data,
    };
    assert_eq!(masked(upload(page.into())).data, page.as_bytes());
    assert_eq!(
        masked(upload(format!("{page}{github}").into_bytes())).data,
        format!("{page}{}***", made_up("gh", "p_")).as_bytes()
    );
    let binary = [&[0xff, 0xd8, 0x00], github.as_bytes()].concat();
    assert_eq!(masked(upload(binary.clone())).data, binary);
}

#[test]
fn a_very_long_value_is_masked_to_its_end() {
    let value = "a1".repeat(5_000);
    assert_eq!(
        redact_secrets(&format!("token: {value}, x")),
        "token: ***, x"
    );
}

#[test]
fn long_hostile_text_is_masked_quickly() {
    let started = std::time::Instant::now();
    for unit in [
        "-----BEGIN PRIVATE KEY-----",
        "token:",
        "a://b:",
        "eyJ.",
        "token=\"",
        "&?=:",
    ] {
        let _ = redact_secrets(&unit.repeat(50_000 / unit.len()));
    }
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
}

fn post(author: &str) -> PostMessage {
    PostMessage {
        project_slug: "p".into(),
        channel: "general".into(),
        author_id: author.into(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        body: "password: hunter2".into(),
        mentions: Vec::new(),
        source: MessageSource::Web,
        external_ref: None,
    }
}

#[tokio::test]
async fn only_what_a_person_types_under_their_own_handle_is_kept() {
    assert_eq!(mask_agent_text(post("sam")).body, "password: ***");
    let edit = UpdateItem {
        title: Some("password: hunter2".into()),
        ..UpdateItem::default()
    };
    typed_by_person("Sam".to_string(), async {
        assert_eq!(mask_agent_text(post("sam")).body, "password: hunter2");
        assert_eq!(mask_agent_text(post("agent")).body, "password: ***");
        assert_eq!(mask_agent_text(edit.clone()).title, edit.title);
        assert_eq!(masked(post("sam")).body, "password: ***");
        let spawned = tokio::spawn(async { mask_agent_text(post("sam")).body });
        assert_eq!(spawned.await.unwrap(), "password: ***");
    })
    .await;
}
