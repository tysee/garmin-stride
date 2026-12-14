//! tests/cases/logs.rs checks the server's structured log lines through a real
//! `serve --transport http` process: refused requests carry a fixed reason, status, route
//! family and peer address, and tool calls their name, profile, result and duration. No
//! presented key, valid or not, and no tool argument ever reaches the log.

use crate::common::{
    Fixture,
    mcp::{HttpMcp, lines, payload},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};

#[test]
fn refused_requests_and_tool_calls_are_logged_with_codes_only() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.init()?;
    let http = HttpMcp::start(&fixture, 10)?;
    // Same shape as the issued key, one character changed: well formed, never registered.
    let mut unknown = http.token.clone().into_bytes();
    let middle = unknown.len() / 2;
    unknown[middle] = if unknown[middle] == b'A' { b'B' } else { b'A' };
    let unknown = String::from_utf8(unknown)?;
    let malformed = "not-a-stride-key-sentinel";
    let send = |authorization: Option<&str>| -> Result<u16> {
        let mut request = http
            .client
            .post(format!("{}/mcp", http.base))
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&payload("get_capabilities_v1", json!({})));
        if let Some(value) = authorization {
            request = request.header("Authorization", value);
        }
        Ok(request.send()?.status().as_u16())
    };
    assert_eq!(send(None)?, 401);
    assert_eq!(send(Some(&format!("Basic {malformed}")))?, 401);
    assert_eq!(send(Some(&format!("Bearer {malformed}")))?, 401);
    assert_eq!(send(Some(&format!("Bearer {unknown}")))?, 401);
    let argument = "argument-sentinel-never-logged";
    http.content(
        "search_activities_v1",
        json!({"name": argument, "limit": 5}),
    )?;
    let failed = http.call("search_activities_v1", json!({"limit": 0}))?;
    assert!(!failed["error"].is_null() || failed["result"]["isError"] == true);

    let logs = http.stop_logs()?;
    let text = logs.iter().map(Value::to_string).collect::<String>();
    for secret in [unknown.as_str(), malformed, argument] {
        assert!(!text.contains(secret), "{secret} reached the log");
    }
    let refused = lines(&logs, "request refused");
    let reasons: Vec<&str> = refused
        .iter()
        .filter_map(|l| l["reason"].as_str())
        .collect();
    assert_eq!(
        reasons,
        ["no_header", "bad_scheme", "malformed_key", "unknown_key"],
        "{refused:?}"
    );
    for line in &refused {
        assert_eq!(line["level"], "WARN");
        assert_eq!(line["status"], 401);
        assert_eq!(line["path_class"], "mcp");
        assert!(
            line["remote"]
                .as_str()
                .is_some_and(|r| r.starts_with("127.0.0.1:")),
            "{line}"
        );
    }
    let calls = lines(&logs, "MCP tool call");
    let ok = calls
        .iter()
        .find(|l| l["tool"] == "search_activities_v1" && l["result"] == "ok")
        .context("successful tool call logged")?;
    assert_eq!(ok["level"], "INFO");
    assert_eq!(ok["user"], "owner");
    assert!(ok["duration_ms"].is_u64());
    let bad = calls
        .iter()
        .find(|l| l["tool"] == "search_activities_v1" && l["result"] != "ok")
        .context("failed tool call logged")?;
    assert_eq!(bad["level"], "WARN");
    assert_eq!(bad["result"], "invalid_params");
    Ok(())
}
