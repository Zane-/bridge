//! `GET /api/items/{id}/checks` and `bridge_pr_checks`, against a fake `gh`.

mod common;

use anyhow::{Context, Result};
use bridge_connectors::CommandOutput;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;

use crate::common::TestServer;

fn ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

async fn pr_item(srv: &TestServer, token: &str, head_sha: &str) -> Result<String> {
    let item = srv
        .post_expect_json(
            "/api/items",
            Some(token),
            json!({
                "project_slug": "penny",
                "title": "A PR",
                "kind": "pr",
                "pr_number": 42,
                "head_sha": head_sha,
            }),
            StatusCode::CREATED,
        )
        .await?;
    Ok(item["id"].as_str().context("item id")?.to_string())
}

#[tokio::test]
async fn failed_checks_carry_their_links_and_redacted_logs() -> Result<()> {
    let head = "a".repeat(40);
    let view = json!({
        "headRefOid": head,
        "statusCheckRollup": [
            {"__typename": "CheckRun", "name": "passes", "status": "COMPLETED",
             "conclusion": "SUCCESS"},
            {"__typename": "CheckRun", "name": "tests", "status": "COMPLETED",
             "conclusion": "FAILURE",
             "detailsUrl": "https://github.com/acme/penny/actions/runs/7/job/9"},
            {"__typename": "CheckRun", "name": "elsewhere", "status": "COMPLETED",
             "conclusion": "FAILURE",
             "detailsUrl": "https://github.com/acme/secret/actions/runs/1/job/2"},
            {"__typename": "StatusContext", "context": "presubmit", "state": "ERROR",
             "targetUrl": "javascript:alert(1)"},
        ],
    });
    let log = "2026-01-02T03:04:05.1234567Z assertion failed\n\
               2026-01-02T03:04:05.2234567Z key ghp_abcdefghijklmnopqrstuvwxyz0123456789\n\
               2026-01-02T03:04:06.1234567Z ##[error]Process completed with exit code 101.\n";
    let srv = TestServer::spawn(
        AuthConfig::fail_closed(),
        vec![ok(view.to_string()), ok(log.to_string())],
    )
    .await?;
    let (_, agent) = srv.mint_token("claude-opus", AgentRole::Agent).await?;
    srv.seed_penny_project_as_admin().await?;
    let item = pr_item(&srv, &agent, &head).await?;

    let body = srv
        .get_json(&format!("/api/items/{item}/checks"), Some(&agent))
        .await?;
    assert_eq!(body["pr_number"], 42);
    assert_eq!(body["stale"], false);
    let failed = body["failed"].as_array().context("failed checks")?;
    let names: Vec<_> = failed.iter().map(|c| c["name"].as_str()).collect();
    assert_eq!(names, [Some("tests"), Some("elsewhere"), Some("presubmit")]);
    let tail = failed[0]["log_tail"].as_str().context("log tail")?;
    assert!(tail.starts_with("assertion failed\n"), "{tail}");
    assert!(!tail.contains("ghp_abcdefghij"), "{tail}");
    // Another repository's job is listed but its log is never read, and a script link is dropped.
    assert!(failed[1]["log_tail"].is_null());
    assert!(failed[2]["url"].is_null());
    let logs: Vec<_> = srv
        .gh_runner
        .calls()
        .into_iter()
        .filter(|call| call.args.first().is_some_and(|a| a == "api"))
        .collect();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].args[1], "repos/acme/penny/actions/jobs/9/logs");
    Ok(())
}

#[tokio::test]
async fn only_actions_job_reads_count_against_the_log_limit() -> Result<()> {
    let job_url = |job: u32| format!("https://github.com/acme/penny/actions/runs/7/job/{job}");
    // Failed checks that name no job: statuses (even one linking to a job) and look-alike links.
    let mut rollup = vec![
        json!({"__typename": "StatusContext", "context": "status", "state": "FAILURE",
               "targetUrl": job_url(1)}),
        json!({"__typename": "CheckRun", "name": "query", "conclusion": "FAILURE",
               "detailsUrl": "https://github.com/acme/penny?actions/runs/7/job/2"}),
        json!({"__typename": "CheckRun", "name": "fragment", "conclusion": "FAILURE",
               "detailsUrl": "https://github.com/acme/penny#actions/runs/7/job/3"}),
    ];
    for name in ["netlify", "vercel"] {
        rollup.push(
            json!({"__typename": "CheckRun", "name": name, "conclusion": "FAILURE",
                           "detailsUrl": "https://example.test/build"}),
        );
    }
    for job in 10..16 {
        rollup.push(
            json!({"__typename": "CheckRun", "name": format!("job {job}"),
                           "conclusion": "FAILURE", "detailsUrl": job_url(job)}),
        );
    }
    let view = json!({ "headRefOid": "a".repeat(40), "statusCheckRollup": rollup });
    let mut outputs = vec![ok(view.to_string())];
    outputs.extend((10..15).map(|job| ok(format!("##[error]job {job} broke\n"))));
    let srv = TestServer::spawn(AuthConfig::fail_closed(), outputs).await?;
    let (_, agent) = srv.mint_token("claude-opus", AgentRole::Agent).await?;
    srv.seed_penny_project_as_admin().await?;
    let item = pr_item(&srv, &agent, &"a".repeat(40)).await?;

    let body = srv
        .get_json(&format!("/api/items/{item}/checks"), Some(&agent))
        .await?;
    let failed = body["failed"].as_array().context("failed checks")?;
    assert_eq!(failed.len(), 11);
    assert!(failed[..5].iter().all(|c| c["log_tail"].is_null()));
    for (check, job) in failed[5..10].iter().zip(10..) {
        assert_eq!(check["log_tail"], format!("##[error]job {job} broke"));
    }
    assert_eq!(
        failed[10]["log_note"],
        "Too many failed checks to fetch every log."
    );
    Ok(())
}

#[tokio::test]
async fn agents_read_the_same_checks_and_an_unreadable_log_is_noted() -> Result<()> {
    let view = json!({
        "headRefOid": "b".repeat(40),
        "statusCheckRollup": [
            {"__typename": "CheckRun", "name": "tests", "conclusion": "TIMED_OUT",
             "detailsUrl": "https://github.com/acme/penny/actions/runs/7/job/9"},
        ],
    });
    let gone = CommandOutput {
        status_code: 1,
        stdout: String::new(),
        stderr: "HTTP 410: Gone".to_string(),
    };
    let srv =
        TestServer::spawn(AuthConfig::fail_closed(), vec![ok(view.to_string()), gone]).await?;
    let (_, agent) = srv.mint_token("claude-opus", AgentRole::Agent).await?;
    srv.seed_penny_project_as_admin().await?;
    // Bridge's head is behind GitHub's.
    let item = pr_item(&srv, &agent, &"a".repeat(40)).await?;

    let session = srv.mcp_initialize(&agent).await?;
    let result = srv
        .mcp_tool_call(
            &agent,
            &session,
            2,
            "bridge_pr_checks",
            json!({ "item_id": item }),
        )
        .await?;
    let text = result.to_string();
    assert!(text.contains("TIMED_OUT"), "{text}");
    assert!(text.contains("GitHub didn't return this log."), "{text}");
    assert_eq!(result["stale"], true, "{text}");

    assert_eq!(
        srv.get_status("/api/items/nope/checks", Some(&agent))
            .await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}
